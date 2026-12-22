use async_stream::try_stream;
use async_trait::async_trait;
use futures::StreamExt;
use haarness_core::{
    CoreError, CoreResult, KeyCheck, ModelProvider, ProviderEvent, ProviderMessage,
    ProviderRequest, ProviderStream, STRUCTURED_OUTPUT_TOOL_NAME, structured_output_tool,
};
use haarness_protocol::{ModelInfo, ProviderInfo};
use reqwest::header::{HeaderName, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::auth::CredentialStore;
use crate::sse::json_stream;

const API_KEY_ENV_VARS: [&str; 3] = [
    "GOOGLE_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_GENERATIVE_AI_API_KEY",
];

fn api_key_from(mut lookup: impl FnMut(&str) -> Option<String>) -> Option<SecretString> {
    API_KEY_ENV_VARS
        .into_iter()
        .find_map(|name| lookup(name).map(SecretString::from))
}

pub struct GeminiProvider {
    client: reqwest::Client,
    id: String,
    name: String,
    base_url: String,
    api_key: Option<SecretString>,
    auth_store: Option<Arc<CredentialStore>>,
    models: Vec<ModelInfo>,
    live_models: crate::live_models::LiveModels,
    discover_models: bool,
    assume_authenticated: bool,
    headers: crate::ProviderHeaders,
}
impl GeminiProvider {
    #[must_use]
    pub fn from_environment() -> Self {
        Self {
            client: reqwest::Client::new(),
            id: "gemini".into(),
            name: "Google Gemini".into(),
            base_url: std::env::var("GEMINI_BASE_URL")
                .unwrap_or_else(|_| "https://generativelanguage.googleapis.com/v1beta".into()),
            api_key: api_key_from(|name| std::env::var(name).ok()),
            auth_store: None,
            models: preferred_models(),
            live_models: crate::live_models::LiveModels::default(),
            discover_models: true,
            assume_authenticated: false,
            headers: crate::ProviderHeaders::default(),
        }
    }
    #[must_use]
    pub fn new(instance: crate::NativeInstance) -> Self {
        let defaults = instance.model_defaults;
        Self {
            client: reqwest::Client::new(),
            id: instance.id,
            name: instance.name,
            base_url: instance.base_url.trim_end_matches('/').to_owned(),
            api_key: instance.api_key.map(SecretString::from),
            auth_store: None,
            models: instance
                .models
                .into_iter()
                .map(|id| configured_model(&id, defaults))
                .collect(),
            live_models: crate::live_models::LiveModels::default(),
            discover_models: instance.discover_models,
            assume_authenticated: instance.assume_authenticated,
            headers: instance.headers,
        }
    }
    #[cfg(test)]
    #[must_use]
    pub fn with_api_key(mut self, key: Option<String>) -> Self {
        if self.api_key.is_none()
            && let Some(key) = key
        {
            self.api_key = Some(SecretString::from(key));
        }
        self
    }
    /// Send requests through `client`: for a provider a project defines, one
    /// that follows no redirect off its server (see [`crate::CredentialFence`]).
    #[must_use]
    pub(crate) fn with_http_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }
    #[must_use]
    pub fn with_auth_store(mut self, store: Option<Arc<CredentialStore>>) -> Self {
        self.auth_store = store;
        self
    }
    fn resolved_api_key(&self) -> Option<String> {
        self.api_key
            .as_ref()
            .map(|key| key.expose_secret().to_owned())
            .or_else(|| {
                self.auth_store
                    .as_ref()?
                    .get(&self.id)
                    .ok()
                    .flatten()?
                    .api_key()
                    .map(str::to_owned)
            })
    }
    pub async fn discover_models(self) -> Self {
        self.refresh_models(true).await;
        self
    }
    async fn fetch_models(&self) -> Option<Vec<ModelInfo>> {
        if !self.discover_models {
            return None;
        }
        let key = self.resolved_api_key();
        if key.is_none() && !self.assume_authenticated && self.headers.is_empty() {
            return None;
        }
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));
        let mut page_token: Option<String> = None;
        let mut models = Vec::new();
        for _ in 0..10 {
            let Ok(mut page_url) = url::Url::parse(&url) else {
                return None;
            };
            page_url.query_pairs_mut().append_pair("pageSize", "1000");
            if let Some(page_token) = &page_token {
                page_url
                    .query_pairs_mut()
                    .append_pair("pageToken", page_token);
            }
            let mut headers = self.headers.map();
            if let Some(key) = &key {
                let Ok(value) = HeaderValue::from_str(key) else {
                    return None;
                };
                headers.insert(HeaderName::from_static("x-goog-api-key"), value);
            }
            let request = self
                .client
                .get(page_url)
                .headers(headers)
                .timeout(std::time::Duration::from_secs(3));
            let response = request
                .send()
                .await
                .ok()
                .and_then(|response| response.error_for_status().ok())?;
            let Ok(body) = response.json::<Value>().await else {
                return None;
            };
            models.extend(
                body["models"]
                    .as_array()?
                    .iter()
                    .filter_map(discovered_model),
            );
            let Some(cursor) = body["nextPageToken"]
                .as_str()
                .filter(|token| !token.is_empty())
            else {
                return Some(free_tier_first(crate::merge_discovered_models(
                    self.models.clone(),
                    models,
                )));
            };
            if page_token.as_deref() == Some(cursor) {
                return None;
            }
            page_token = Some(cursor.to_owned());
        }
        None
    }

    #[cfg(test)]
    fn for_test(base_url: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            id: "gemini".into(),
            name: "Google Gemini".into(),
            base_url,
            api_key: Some(SecretString::from("test")),
            auth_store: None,
            models: preferred_models(),
            live_models: crate::live_models::LiveModels::default(),
            discover_models: true,
            assume_authenticated: false,
            headers: crate::ProviderHeaders::default(),
        }
    }
}

#[async_trait]
impl ModelProvider for GeminiProvider {
    async fn refresh_models(&self, force: bool) {
        self.live_models
            .refresh(force, || self.fetch_models())
            .await;
    }
    async fn check_api_key(&self, key: &str) -> KeyCheck {
        let Ok(key) = HeaderValue::from_str(key) else {
            return KeyCheck::Unsupported;
        };
        let mut headers = self.headers.map();
        headers.insert(HeaderName::from_static("x-goog-api-key"), key);
        let request = self
            .client
            .get(format!(
                "{}/models?pageSize=1",
                self.base_url.trim_end_matches('/')
            ))
            .headers(headers);
        crate::key_check::check(&self.name, request).await
    }
    fn id(&self) -> &str {
        &self.id
    }
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            authenticated: self.resolved_api_key().is_some()
                || self.assume_authenticated
                || !self.headers.is_empty(),
            models: self.live_models.get(&self.models),
        }
    }
    async fn stream(
        &self,
        request: ProviderRequest,
        cancel: CancellationToken,
    ) -> CoreResult<ProviderStream> {
        let limits = request.parameters.limits;
        let key = self.resolved_api_key();
        if key.is_none() && !self.assume_authenticated && self.headers.is_empty() {
            return Err(CoreError::Provider(format!(
                "{name} isn't connected: its API key is not configured. Connect {name} to add a key.",
                name = self.name
            )));
        }
        let url = format!(
            "{}/models/{}:streamGenerateContent?alt=sse",
            self.base_url.trim_end_matches('/'),
            request.model
        );
        let mut contents = gemini_contents(request.messages)?;
        sign_unsigned_calls(&mut contents, &request.model);
        let structured_output = request.output_schema;
        let mut requested_tools = request.tools;
        if let Some(schema) = structured_output.as_ref() {
            requested_tools.retain(|tool| tool.name != STRUCTURED_OUTPUT_TOOL_NAME);
            requested_tools.push(structured_output_tool(schema));
        }
        let forced = structured_output.is_some();
        let declarations: Vec<_> = requested_tools
            .into_iter()
            .map(|t| {
                let schema = crate::tool_schema::gemini_compatible(t.input_schema);
                let schema = if forced {
                    without_max_items(schema)
                } else {
                    schema
                };
                json!({"name":t.name,"description":t.description,"parametersJsonSchema":schema})
            })
            .collect();
        let mut body =
            json!({"systemInstruction":{"parts":[{"text":request.system}]},"contents":contents});
        // A request without tools (compacting a chat) leaves the field out:
        // Vertex refuses an empty declaration list ("tool_type must have one
        // initialized field").
        if !declarations.is_empty() {
            body["tools"] = json!([{"functionDeclarations": declarations}]);
        }
        if structured_output.is_some() {
            body["toolConfig"] = json!({"functionCallingConfig":{"mode":"ANY"}});
        }
        if let Some(thinking) = request.reasoning_effort.as_deref().and_then(|effort| {
            thinking_config(&request.model, effort, request.parameters.max_output_tokens)
        }) {
            body["generationConfig"] = json!({ "thinkingConfig": thinking });
        }
        let parameters = &request.parameters;
        if let Some(temperature) = parameters.temperature {
            body["generationConfig"]["temperature"] = json!(temperature);
        }
        if let Some(top_p) = parameters.top_p {
            body["generationConfig"]["topP"] = json!(top_p);
        }
        if let Some(top_k) = parameters.top_k {
            body["generationConfig"]["topK"] = json!(top_k);
        }
        if let Some(limit) = parameters.max_output_tokens.filter(|limit| *limit > 0) {
            body["generationConfig"]["maxOutputTokens"] = json!(limit);
        }
        let mut headers = self.headers.map();
        crate::apply_request_headers(&mut headers, &parameters.headers);
        if let Some(key) = key {
            headers.insert(
                HeaderName::from_static("x-goog-api-key"),
                HeaderValue::from_str(&key).map_err(provider_error)?,
            );
        }
        let response =
            crate::sse::send(self.client.post(url).headers(headers).json(&body), limits).await?;
        let trace = crate::RequestTrace::of(&response);
        let provider_id = self.id.clone();
        let writes_uncounted = writes_cache_uncounted(&request.model);
        let mut events = json_stream(response, &trace, cancel, limits);
        Ok(Box::pin(try_stream! {
            let mut call_index = 0_u64;
            while let Some(event)=events.next().await {
                let event=event?;
                if let Some(parts)=event.pointer("/candidates/0/content/parts").and_then(Value::as_array) {
                    for part in parts {
                        if let Some(text)=part.get("text").and_then(Value::as_str).filter(|text| !text.is_empty()) {
                            if part.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                                yield ProviderEvent::ReasoningDelta(text.into());
                            } else {
                                yield ProviderEvent::TextDelta(text.into());
                            }
                        }
                        if let Some(call)=part.get("functionCall") {
                            call_index += 1;
                            let response_id = event.get("responseId").and_then(Value::as_str).unwrap_or("response");
                            let mut provider_metadata = json!({});
                            if let Some(signature) = part.get("thoughtSignature") { provider_metadata["thoughtSignature"] = signature.clone(); }
                            if let Some(id) = call.get("id") { provider_metadata["functionCallId"] = id.clone(); }
                            if provider_metadata.as_object().is_some_and(serde_json::Map::is_empty) { provider_metadata = Value::Null; }
                            let name = call.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
                            let arguments = call.get("args").cloned().unwrap_or(Value::Null);
                            if structured_output.is_some() && name == STRUCTURED_OUTPUT_TOOL_NAME {
                                yield ProviderEvent::StructuredOutput(arguments);
                            } else {
                                yield ProviderEvent::ToolCall {
                                    call_id: call.get("id").and_then(Value::as_str).map_or_else(|| format!("gemini-{response_id}-{call_index}"), str::to_owned),
                                    name,
                                    arguments,
                                    provider_metadata,
                                };
                            }
                        }
                    }
                }
                if let Some(usage)=event.get("usageMetadata") { yield gemini_usage(usage, writes_uncounted); }
                if event.pointer("/candidates/0/finishReason").is_some() {
                    let reason = event.pointer("/candidates/0/finishReason").and_then(Value::as_str).unwrap_or("completed");
                    trace.mark_finished();
                    crate::log_blocked_finish(&provider_id, reason, trace.id(), event["responseId"].as_str());
                    yield ProviderEvent::Finished { reason: reason.into() };
                }
                if let Some(reason) = event.pointer("/promptFeedback/blockReason").and_then(Value::as_str).filter(|reason| *reason != "BLOCK_REASON_UNSPECIFIED") {
                    let reason = if haarness_core::ProviderEvent::finish_error(reason).is_some() { reason } else { "SAFETY" };
                    trace.mark_finished();
                    crate::log_blocked_finish(&provider_id, reason, trace.id(), event["responseId"].as_str());
                    yield ProviderEvent::Finished { reason: reason.into() };
                }
            }
        }))
    }
}
/// Forced function calling (`ANY`) compiles every declaration into a decoding
/// grammar, and Gemini answers 400 "invalid argument" to an array bound over
/// complex items (`browser_fill_form`'s 100 `anyOf` fields). The runtime still
/// validates each call against the full schema.
pub(crate) fn without_max_items(mut schema: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.remove("maxItems");
                object.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut schema);
    schema
}

/// Whether Google bills cache writes for `model` without counting them:
/// from 2027-01-12, "cache writes on all Gemini 4 models cost 1.25x your
/// service tier's base input rate" (its pricing page, 2026-12-21), while a
/// response's usage names only the tokens read from the cache. Helium is one
/// of them: Google's own model list names `gemini-4-helium` "Gemini 4
/// Helium", and `gemini-helium` answers as it.
fn writes_cache_uncounted(model: &str) -> bool {
    gemini_generation(model).is_some_and(|generation| generation >= 4)
}

/// The fewest prompt tokens a Gemini 4 request is cached at: "Requests need
/// at least 4,096 input tokens on Gemini 4 and Gemini 3 models" (Google's
/// caching page, 2026-12-21). A shorter one writes nothing.
const GEMINI_4_MIN_CACHED_PROMPT: u64 = 4_096;

/// A Gemini usage report's counts. Where writes go uncounted (see
/// [`writes_cache_uncounted`]), every prompt token not read from the cache
/// of a prompt long enough to be cached is counted as written: Google writes
/// no more than those, so a request's price is never shown below what Google
/// charges. The price table's write rate is the input rate until writes
/// cost more.
fn gemini_usage(usage: &Value, writes_uncounted: bool) -> ProviderEvent {
    let count = |name: &str| usage[name].as_u64().unwrap_or(0);
    let input_tokens = count("promptTokenCount");
    let cache_read_tokens = count("cachedContentTokenCount").min(input_tokens);
    ProviderEvent::Usage {
        input_tokens,
        output_tokens: count("candidatesTokenCount") + count("thoughtsTokenCount"),
        cache_read_tokens,
        cache_write_tokens: if writes_uncounted && input_tokens >= GEMINI_4_MIN_CACHED_PROMPT {
            input_tokens - cache_read_tokens
        } else {
            0
        },
    }
}

/// The element names Gemini 4's models go by.
const GEMINI_4_ELEMENTS: &[&str] = &["hydrogen", "helium", "carbon", "neon", "argon"];

/// The generation a Gemini model id names: 3 for `gemini-3.8-flash` and
/// `gemini-3-pro-preview`, 4 for `gemini-4-argon`, nothing for an alias such
/// as `gemini-flash-latest`. A `models/` or provider prefix is ignored.
fn gemini_generation(id: &str) -> Option<u32> {
    gemini_version(id).map(|(generation, _)| generation)
}

/// The version a Gemini model id names: (3, 8) for `gemini-3.8-flash`,
/// (4, 0) for `gemini-4-argon`. A model named after an element without a
/// number is a Gemini 4 model: Google released Helium as `gemini-helium`
/// (2026-12-18), and `gemini-4-helium` answers as the same model.
pub(crate) fn gemini_version(id: &str) -> Option<(u32, u32)> {
    let name = id.rsplit('/').next()?.strip_prefix("gemini-")?;
    if GEMINI_4_ELEMENTS
        .iter()
        .any(|element| name.split('-').next() == Some(element))
    {
        return Some((4, 0));
    }
    let number = |text: &str| -> Option<(u32, usize)> {
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        Some((text[..digits].parse().ok()?, digits))
    };
    let (major, digits) = number(name)?;
    let minor = name[digits..]
        .strip_prefix('.')
        .and_then(number)
        .map_or(0, |(minor, _)| minor);
    Some((major, minor))
}

/// The `thinkingConfig` for `effort`, or `None` to leave thinking to the
/// model. Gemini 3 and later think at a level. Earlier models take a token
/// budget, and their thinking counts against the response's output limit, so
/// with a limit set thinking gets at most half of it and the answer keeps room
/// (a short structured verdict under a small limit would otherwise end before
/// it began).
fn thinking_config(model: &str, effort: &str, output_limit: Option<u64>) -> Option<Value> {
    if uses_thinking_level(model) {
        let levels = gemini_reasoning_efforts(model);
        let level = match effort {
            "none" | "minimal" if levels.contains(&"minimal") => "minimal",
            "none" | "minimal" | "low" => "low",
            "medium" => "medium",
            "high" => "high",
            // `max` and any stronger word a client sends go as the
            // strongest level the model takes.
            _ if levels.contains(&"xhigh") => "xhigh",
            _ => "high",
        };
        return Some(json!({"thinkingLevel":level,"includeThoughts":true}));
    }
    let budget: u64 = match effort {
        "none" | "minimal" => 0,
        "low" => 2048,
        "high" => 24_576,
        _ => 8192,
    };
    if !model.starts_with("gemini-2.5") && budget == 0 {
        return None;
    }
    // Gemini 2.5 Pro cannot disable thinking (minimum 128); Flash-Lite
    // thinks at least 512 tokens when it thinks at all.
    let pro = model.starts_with("gemini-2.5-pro");
    let least = if pro {
        128
    } else if model.contains("flash-lite") {
        512
    } else {
        1
    };
    let budget = match output_limit.filter(|limit| *limit > 0) {
        // Half the limit is less than the model thinks at all: Pro thinks
        // its least, and a model that can stop thinking stops.
        Some(limit) if budget > 0 => match budget.min(limit / 2) {
            half if half >= least => half,
            _ if pro => least,
            _ => 0,
        },
        _ => budget,
    };
    let budget = if pro { budget.max(least) } else { budget };
    Some(json!({"thinkingBudget":budget,"includeThoughts":true}))
}

/// Gemini 3 and later think at a `thinkingLevel`. Through Vertex, Gemini 4
/// Argon, 3.1 Pro and 3.7/3.8 Flash answer a `thinkingBudget` with a 400.
pub(crate) fn uses_thinking_level(id: &str) -> bool {
    gemini_generation(id).is_some_and(|generation| generation >= 3)
}

/// The thinking levels a Gemini model takes. The Models API says only
/// whether a model thinks, so the version decides: Gemini 4 Argon answers
/// `minimal` with a 400, as Flash from 3.7 and Pro from 3.1 do, and every
/// later version is assumed to follow them; Pro before 3.1 takes low or high.
/// Of Gemini 4, Neon and Hydrogen also take `xhigh`, which Argon and Carbon
/// answer with a 400 (probed 2026-11-19 on the Gemini API and Vertex), and
/// Helium takes every level from `minimal` to `xhigh` (probed 2026-12-21).
pub(crate) fn gemini_reasoning_efforts(id: &str) -> Vec<&'static str> {
    let name = id.rsplit('/').next().unwrap_or(id);
    let segment = |word: &str| name.split(['-', '.']).any(|part| part == word);
    let pro = segment("pro");
    match gemini_version(name) {
        Some(version) if version >= (4, 0) && segment("helium") => {
            vec!["minimal", "low", "medium", "high", "xhigh"]
        }
        Some(version) if version >= (4, 0) && (segment("neon") || segment("hydrogen")) => {
            vec!["low", "medium", "high", "xhigh"]
        }
        Some(version) if version >= (3, 7) || (pro && version >= (3, 1)) => {
            vec!["low", "medium", "high"]
        }
        Some(_) if pro => vec!["low", "high"],
        _ => vec!["minimal", "low", "medium", "high"],
    }
}

fn model(id: &str) -> ModelInfo {
    crate::catalog::annotate(
        "gemini",
        ModelInfo {
            id: id.into(),
            display_name: id.into(),
            reasoning: true,
            reasoning_efforts: gemini_reasoning_efforts(id)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            images: true,
            video: true,
            tools: true,
            context_window: None,
            max_output_tokens: None,
            pricing: None,
        },
    )
}

fn configured_model(id: &str, defaults: crate::CompatibleModelDefaults) -> ModelInfo {
    let mut info = model(id);
    if let Some(value) = defaults.reasoning {
        info.reasoning = value;
        if !value {
            info.reasoning_efforts.clear();
        }
    }
    if let Some(value) = defaults.images {
        info.images = value;
    }
    if let Some(value) = defaults.video {
        info.video = value;
    }
    if let Some(value) = defaults.tools {
        info.tools = value;
    }
    if defaults.context_window.is_some() {
        info.context_window = defaults.context_window;
    }
    if defaults.max_output_tokens.is_some() {
        info.max_output_tokens = defaults.max_output_tokens;
    }
    info
}

/// An entry of the Models API that Haarness can chat with: one that takes
/// `generateContent`, whatever its name, unless its name marks it as a media,
/// speech or specialty model.
fn discovered_model(entry: &Value) -> Option<ModelInfo> {
    let methods = entry["supportedGenerationMethods"].as_array()?;
    if !methods.iter().any(|method| method == "generateContent") {
        return None;
    }
    let id = entry["name"]
        .as_str()?
        .trim_start_matches("models/")
        .to_owned();
    if !supports_harness_chat(&id) {
        return None;
    }
    let mut info = model(&id);
    if let Some(name) = entry["displayName"]
        .as_str()
        .filter(|name| !name.is_empty())
    {
        name.clone_into(&mut info.display_name);
    }
    if let Some(limit) = entry["inputTokenLimit"].as_u64().filter(|limit| *limit > 0) {
        info.context_window = Some(limit);
    }
    if let Some(limit) = entry["outputTokenLimit"]
        .as_u64()
        .filter(|limit| *limit > 0)
    {
        info.max_output_tokens = Some(limit);
    }
    if let Some(thinking) = entry["thinking"].as_bool() {
        info.reasoning = thinking;
        if !thinking {
            info.reasoning_efforts.clear();
        }
    }
    Some(info)
}

/// Words are matched as whole name segments, so `gemini-3.8-flash-delivery`
/// is not a live model.
fn supports_harness_chat(id: &str) -> bool {
    let unsupported = [
        "image",
        // Image models named after the brand rather than `image`.
        "nano-banana",
        "tts",
        "live",
        "native-audio",
        "omni",
        "transcribe",
        // Specialty models that need their own tools; the Cloud router skips them too.
        "robotics",
        "computer-use",
        // Lyria writes music and answers in audio; the Antigravity agents
        // refuse function calling and Deep Research takes only the
        // Interactions API (probed 2026-12-13), so none can run a chat.
        "lyria",
        "antigravity",
        "deep-research",
        // Gemma through this API refuses system instructions and tools.
        "gemma",
    ];
    let segments = format!("-{}-", id.to_ascii_lowercase().replace('.', "-"));
    !id.is_empty()
        && !unsupported
            .iter()
            .any(|word| segments.contains(&format!("-{word}-")))
}

/// The version of a model a free Google AI Studio key can use, when `id`
/// names one: `gemini-3.8-flash` is (3, 8) and `gemini-4-hydrogen` (4, 0); a
/// Lite, preview, dated or otherwise varied model is not. Hydrogen is Gemini
/// 4's fast model and has a free tier, as Flash had before it.
fn free_tier_version(id: &str) -> Option<(u32, u32)> {
    let name = id.strip_prefix("gemini-")?;
    let version = name
        .strip_suffix("-flash")
        .or_else(|| name.strip_suffix("-hydrogen"))?;
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// The models with Google's newest free-tier model first, the rest in their
/// order. A new connection, and a chat that names no model, starts on the
/// first model of the list: Gemini 4 Hydrogen (or, before it, Flash) works on
/// a free Google AI Studio key, where Neon, Carbon and Argon have no free
/// tier and fail the first message. A model someone chose stays chosen.
fn free_tier_first(mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let newest = models
        .iter()
        .enumerate()
        .filter_map(|(index, model)| Some((free_tier_version(&model.id)?, index)))
        .max_by_key(|(version, index)| (*version, std::cmp::Reverse(*index)))
        .map(|(_, index)| index);
    if let Some(index) = newest {
        let free = models.remove(index);
        models.insert(0, free);
    }
    models
}

/// The models offered before Google's list arrives, or when it can't be
/// read. Not Gemini 4 Argon, which new projects can't call since 2026-12-15,
/// nor Gemini 2.5, which Google stopped serving to new users on 2026-12-01.
pub(crate) fn preferred_models() -> Vec<ModelInfo> {
    free_tier_first(vec![
        model("gemini-4-carbon"),
        model("gemini-4-neon"),
        model("gemini-helium"),
        model("gemini-4-hydrogen"),
        model("gemini-3.8-flash"),
        model("gemini-3.6-flash"),
        model("gemini-3.5-flash"),
        model("gemini-3.5-flash-lite"),
        model("gemini-3.1-flash-lite"),
        model("gemini-3.1-pro-preview"),
        model("gemini-3-flash-preview"),
    ])
}
fn provider_error(error: impl std::fmt::Display) -> CoreError {
    CoreError::Provider(error.to_string())
}

/// What Google asks a replayed function call to carry in place of a thought
/// signature it no longer has.
const SKIP_SIGNATURE_CHECK: &str = "skip_thought_signature_validator";

/// Whether `model` refuses a function call of the current turn that comes
/// without its thought signature ("Function call is missing a
/// thought_signature in functionCall parts"): Gemini 3 and later, and a
/// Gemini name without a version, which follows the current models.
fn checks_call_signatures(model: &str) -> bool {
    let name = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase();
    name.starts_with("gemini-") && gemini_generation(&name).is_none_or(|generation| generation >= 3)
}

/// Give the first function call of each model content that has no thought
/// signature the one Google takes in place of a lost signature. Gemini signs
/// the first call of every step and refuses a request whose current turn has
/// an unsigned one: a side question replayed the model's parallel calls one
/// by one, which left every call after the first unsigned. Calls Haarness
/// made for the person, or that another model made, carry it too.
/// Signatures the model gave are kept as they are.
fn sign_unsigned_calls(contents: &mut [Value], model: &str) {
    if !checks_call_signatures(model) {
        return;
    }
    for content in contents
        .iter_mut()
        .filter(|content| content["role"] == "model")
    {
        let Some(parts) = content["parts"].as_array_mut() else {
            continue;
        };
        if let Some(first) = parts
            .iter_mut()
            .find(|part| part.get("functionCall").is_some())
            && first.get("thoughtSignature").is_none()
        {
            first["thoughtSignature"] = json!(SKIP_SIGNATURE_CHECK);
        }
    }
}

fn gemini_contents(messages: Vec<ProviderMessage>) -> CoreResult<Vec<Value>> {
    let mut contents = Vec::new();
    let mut function_ids = std::collections::HashMap::new();
    for message in messages {
        match message {
            ProviderMessage::Text { role, content } if role != "developer" => {
                contents.push(json!({
                    "role": if role == "assistant" { "model" } else { "user" },
                    "parts": [{"text": content}]
                }))
            }
            ProviderMessage::Media {
                role,
                content,
                attachments,
            } if role != "developer" => {
                let media = crate::media::load_all_with_limit(&attachments, 10 * 1024 * 1024)?;
                let text = !content.trim().is_empty();
                let mut parts = Vec::with_capacity(media.len() + usize::from(text));
                if text {
                    parts.push(json!({"text": content}));
                }
                parts.extend(media.into_iter().map(
                    |item| json!({"inlineData": {"mimeType": item.mime_type, "data": item.base64}}),
                ));
                contents.push(json!({
                    "role": if role == "assistant" { "model" } else { "user" },
                    "parts": parts,
                }));
            }
            ProviderMessage::Text { .. } | ProviderMessage::Media { .. } => {}
            ProviderMessage::ToolCall {
                call_id,
                name,
                arguments,
                provider_metadata,
                ..
            } => {
                let mut part = json!({"functionCall": {"name": name, "args": arguments}});
                if let Some(id) = provider_metadata
                    .get("functionCallId")
                    .and_then(Value::as_str)
                {
                    part["functionCall"]["id"] = json!(id);
                    function_ids.insert(call_id, id.to_owned());
                }
                if let Some(signature) = provider_metadata
                    .get("thoughtSignature")
                    .and_then(Value::as_str)
                {
                    part["thoughtSignature"] = Value::String(signature.into());
                }
                contents.push(json!({"role": "model", "parts": [part]}));
            }
            ProviderMessage::ToolResult {
                call_id,
                name,
                output,
                attachments,
                ..
            } => {
                let media = crate::media::load_all_with_limit(&attachments, 10 * 1024 * 1024)?;
                let mut response = json!({
                    "name": name,
                    "response": {"name": name, "content": output}
                });
                if let Some(id) = function_ids.get(&call_id) {
                    response["id"] = json!(id);
                }
                // A tool result's media rides with its response.
                let parts: Vec<Value> = std::iter::once(json!({"functionResponse": response}))
                    .chain(media.into_iter().map(|item| {
                        json!({"inlineData": {"mimeType": item.mime_type, "data": item.base64}})
                    }))
                    .collect();
                contents.push(json!({"role": "user", "parts": parts}));
            }
        }
    }
    // Parallel calls belong to a single model content, and their responses to
    // one user content. Keep signatures on their original parts. A message
    // after tool results starts a content of its own: Vertex refuses text
    // that follows a function response in one content ("Requests ending with
    // a model turn are not supported"), which is what a message sent after a
    // stopped tool call produced.
    let responds = |content: &Value| {
        content["parts"].as_array().is_some_and(|parts| {
            parts
                .iter()
                .any(|part| part.get("functionResponse").is_some())
        })
    };
    let mut grouped: Vec<Value> = Vec::new();
    for content in contents {
        if let Some(previous) = grouped.last_mut().filter(|previous| {
            previous["role"] == content["role"] && (!responds(previous) || responds(&content))
        }) {
            previous["parts"]
                .as_array_mut()
                .unwrap()
                .extend(content["parts"].as_array().unwrap().iter().cloned());
        } else {
            grouped.push(content);
        }
    }
    Ok(grouped)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use axum::{
        Json, Router,
        extract::{Query, State},
        http::header::CONTENT_TYPE,
        routing::{get, post},
    };
    use futures::StreamExt;
    use parking_lot::Mutex;
    use secrecy::ExposeSecret;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    use haarness_core::{ModelProvider, ProviderEvent, ProviderMessage, ProviderRequest};

    use super::{
        GeminiProvider, api_key_from, discovered_model, gemini_contents, gemini_reasoning_efforts,
        sign_unsigned_calls, thinking_config, uses_thinking_level,
    };

    #[derive(Clone, Default)]
    struct FixtureState(Arc<Mutex<Vec<Value>>>);

    /// Gemini 4's cache writes cost more than input from 2027-01-12 and go
    /// uncounted: every prompt token not read from the cache counts as
    /// written, so the price shown is never below Google's charge. Older
    /// Gemini models count none.
    #[test]
    fn gemini_4_prompt_tokens_not_read_from_the_cache_count_as_written() {
        for model in [
            "gemini-4-neon",
            "gemini-4-hydrogen",
            "gemini-4-carbon",
            "gemini-4-argon",
            "gemini-helium",
            "gemini-4-helium",
            "models/gemini-helium",
        ] {
            assert!(super::writes_cache_uncounted(model), "{model}");
        }
        for model in [
            "gemini-3.8-flash",
            "gemini-3.1-pro-preview",
            "gemini-2.5-pro",
            "gemini-flash-latest",
        ] {
            assert!(!super::writes_cache_uncounted(model), "{model}");
        }
        let usage = json!({
            "promptTokenCount": 100_000,
            "cachedContentTokenCount": 60_000,
            "candidatesTokenCount": 1_500,
            "thoughtsTokenCount": 500
        });
        let ProviderEvent::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
        } = super::gemini_usage(&usage, true)
        else {
            panic!("a usage event");
        };
        assert_eq!(
            (
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens
            ),
            (100_000, 2_000, 60_000, 40_000)
        );
        let ProviderEvent::Usage {
            cache_write_tokens, ..
        } = super::gemini_usage(&usage, false)
        else {
            panic!("a usage event");
        };
        assert_eq!(cache_write_tokens, 0);
        // A prompt shorter than Google caches writes nothing.
        let written = |prompt: u64| {
            let usage = json!({"promptTokenCount": prompt, "candidatesTokenCount": 1});
            match super::gemini_usage(&usage, true) {
                ProviderEvent::Usage {
                    cache_write_tokens, ..
                } => cache_write_tokens,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(written(4_095), 0);
        assert_eq!(written(4_096), 4_096);
    }

    #[test]
    fn the_gemini_api_takes_the_default_image_budget() {
        // Google raised the inline request size past 20 MB; a stricter cut
        // would leave out screenshots a request could carry.
        let provider = GeminiProvider::for_test("http://127.0.0.1:9".into());
        assert_eq!(
            provider.image_limits("gemini-2.5-flash"),
            haarness_core::ImageLimits::default()
        );
    }

    async fn structured_content(
        State(state): State<FixtureState>,
        Json(request): Json<Value>,
    ) -> ([(axum::http::HeaderName, &'static str); 1], String) {
        state.0.lock().push(request);
        let stream = r#"data: {"responseId":"response-1","candidates":[{"content":{"parts":[{"functionCall":{"name":"StructuredOutput","args":{"count":4}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3}}

"#;
        ([(CONTENT_TYPE, "text/event-stream")], stream.into())
    }

    async fn malformed_call(
        State(state): State<FixtureState>,
        Json(request): Json<Value>,
    ) -> ([(axum::http::HeaderName, &'static str); 1], String) {
        state.0.lock().push(request);
        let stream = r#"data: {"responseId":"response-1","candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"read","args":{"path":"a.txt"}},"thoughtSignature":"sig"}]}}]}

data: {"responseId":"response-1","candidates":[{"content":{"role":"model"},"finishReason":"MALFORMED_FUNCTION_CALL","finishMessage":"Malformed function call: call:read{path:b.txt"}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3}}

"#;
        ([(CONTENT_TYPE, "text/event-stream")], stream.into())
    }

    #[test]
    fn api_key_lookup_uses_google_then_gemini_then_compatibility_name() {
        let mut requested = Vec::new();
        let key = api_key_from(|name| {
            requested.push(name.to_owned());
            Some("unused fixture".to_owned())
        });
        assert!(key.is_some());
        assert_eq!(requested, ["GOOGLE_API_KEY"]);

        let mut requested = Vec::new();
        let key = api_key_from(|name| {
            requested.push(name.to_owned());
            (name != "GOOGLE_API_KEY").then(|| "unused fixture".to_owned())
        });
        assert!(key.is_some());
        assert_eq!(requested, ["GOOGLE_API_KEY", "GEMINI_API_KEY"]);

        let mut requested = Vec::new();
        let key = api_key_from(|name| {
            requested.push(name.to_owned());
            (name == "GOOGLE_GENERATIVE_AI_API_KEY").then(|| "unused fixture".to_owned())
        });
        assert!(key.is_some());
        assert_eq!(
            requested,
            [
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOGLE_GENERATIVE_AI_API_KEY"
            ]
        );
    }

    #[test]
    fn configured_gemini_transport_keeps_custom_identity_and_video_metadata() {
        let provider = GeminiProvider::new(crate::NativeInstance {
            id: "enterprise-gemini".into(),
            name: "Enterprise Gemini Gateway".into(),
            base_url: "https://models.example.test/gemini/v1beta/".into(),
            api_key: None,
            models: vec!["vendor-flash".into()],
            discover_models: false,
            model_defaults: crate::CompatibleModelDefaults {
                video: Some(true),
                tools: Some(false),
                ..Default::default()
            },
            assume_authenticated: false,
            headers: crate::ProviderHeaders::parse(BTreeMap::from([(
                "Authorization".into(),
                "Bearer fixture".into(),
            )]))
            .unwrap(),
        });

        let info = provider.info();
        assert_eq!(provider.id(), "enterprise-gemini");
        assert_eq!(info.name, "Enterprise Gemini Gateway");
        assert!(info.authenticated);
        assert_eq!(info.models[0].id, "vendor-flash");
        assert!(info.models[0].video);
        assert!(!info.models[0].tools);
        assert_eq!(
            provider.base_url,
            "https://models.example.test/gemini/v1beta"
        );
    }

    #[test]
    fn stored_gemini_auth_is_the_final_composition_fallback() {
        let provider = GeminiProvider {
            client: reqwest::Client::new(),
            id: "gemini".into(),
            name: "Google Gemini".into(),
            base_url: "http://unused.invalid".into(),
            api_key: None,
            auth_store: None,
            models: Vec::new(),
            live_models: crate::live_models::LiveModels::default(),
            discover_models: true,
            assume_authenticated: false,
            headers: crate::ProviderHeaders::default(),
        }
        .with_api_key(Some("stored fixture".into()));
        assert_eq!(
            provider.api_key.as_ref().unwrap().expose_secret(),
            "stored fixture"
        );

        let provider = GeminiProvider::for_test("http://unused.invalid".into())
            .with_api_key(Some("stored fixture".into()));
        assert_eq!(provider.api_key.as_ref().unwrap().expose_secret(), "test");
    }

    async fn models(
        Query(query): Query<std::collections::HashMap<String, String>>,
    ) -> Json<serde_json::Value> {
        if query.contains_key("pageToken") {
            Json(json!({
                "models": [{
                    "name": "models/gemini-future-4-flash",
                    "displayName": "Gemini Future 4 Flash",
                    "inputTokenLimit": 2_097_152,
                    "outputTokenLimit": 131_072,
                    "supportedGenerationMethods": ["generateContent"]
                }]
            }))
        } else {
            Json(json!({
                "models": [{
                    "name": "models/gemini-3.7-flash",
                    "supportedGenerationMethods": ["generateContent"]
                }],
                "nextPageToken": "page-2"
            }))
        }
    }

    #[tokio::test]
    async fn discovery_follows_every_models_page() {
        let router = Router::new().route("/models", get(models));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = GeminiProvider::for_test(format!("http://{address}"))
            .discover_models()
            .await;
        let models = provider.info().models;
        // The newest Flash the key lists leads the discovered list too.
        assert_eq!(models[0].id, "gemini-3.7-flash");
        let future = models
            .iter()
            .find(|model| model.id == "gemini-future-4-flash")
            .unwrap();
        assert_eq!(future.context_window, Some(2_097_152));
        assert_eq!(future.max_output_tokens, Some(131_072));
    }

    #[test]
    fn a_new_connection_starts_on_the_newest_free_tier_model_and_keeps_the_rest_choosable() {
        let ids = |models: Vec<haarness_protocol::ModelInfo>| -> Vec<String> {
            models.into_iter().map(|model| model.id).collect()
        };
        // Before discovery: Hydrogen, then Gemini 4's paid models and the
        // rest as listed.
        let listed = ids(super::preferred_models());
        assert_eq!(
            listed[..5],
            [
                "gemini-4-hydrogen",
                "gemini-4-carbon",
                "gemini-4-neon",
                "gemini-helium",
                "gemini-3.8-flash"
            ]
        );
        assert_eq!(listed.len(), 11);
        // Models Google no longer serves to new projects are not offered.
        for retired in [
            "gemini-3.7-flash",
            "gemini-4-argon",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ] {
            assert!(!listed.iter().any(|id| id == retired), "{retired}");
        }
        // A newer free-tier model Google lists leads, a Hydrogen before a
        // Flash of an older generation; Lite, preview and dated models never
        // do.
        let models = [
            "gemini-4-neon",
            "gemini-4-hydrogen",
            "gemini-3.8-flash",
            "gemini-4.1-hydrogen-preview",
            "gemini-4.1-hydrogen-001",
            "gemini-3.9-flash-lite",
        ];
        let found = super::free_tier_first(models.iter().map(|id| super::model(id)).collect());
        assert_eq!(
            ids(found),
            [
                "gemini-4-hydrogen",
                "gemini-4-neon",
                "gemini-3.8-flash",
                "gemini-4.1-hydrogen-preview",
                "gemini-4.1-hydrogen-001",
                "gemini-3.9-flash-lite",
            ]
        );
        let found = ids(super::free_tier_first(vec![
            super::model("gemini-4-argon"),
            super::model("gemini-3.8-flash"),
            super::model("gemini-3.9-flash"),
        ]));
        assert_eq!(
            found,
            ["gemini-3.9-flash", "gemini-4-argon", "gemini-3.8-flash"]
        );
        // Without a free-tier model the list is left as it is.
        let other = ids(super::free_tier_first(vec![
            super::model("gemini-4-argon"),
            super::model("gemini-3.1-pro-preview"),
        ]));
        assert_eq!(other, ["gemini-4-argon", "gemini-3.1-pro-preview"]);
        assert_eq!(super::free_tier_version("gemini-4-flash"), Some((4, 0)));
        assert_eq!(
            super::free_tier_version("gemini-4.1-hydrogen"),
            Some((4, 1))
        );
        assert_eq!(super::free_tier_version("gemini-4-neon"), None);
    }

    #[tokio::test]
    async fn structured_output_uses_any_function_mode_and_a_distinct_event() {
        let state = FixtureState::default();
        let router = Router::new()
            .route(
                "/models/gemini-test:streamGenerateContent",
                post(structured_content),
            )
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = GeminiProvider::for_test(format!("http://{address}"));
        let mut stream = provider
            .stream(
                ProviderRequest {
                    model: "gemini-test".into(),
                    system: "test".into(),
                    messages: vec![ProviderMessage::Text {
                        role: "user".into(),
                        content: "count".into(),
                    }],
                    tools: vec![haarness_core::ToolDefinition {
                        name: "fill".into(),
                        description: "Fill fields".into(),
                        input_schema: json!({"type":"object","properties":{"fields":{
                            "type":"array","maxItems":100,"minItems":1,
                            "items":{"anyOf":[{"type":"object","properties":{"value":{"type":"string","maxLength":2048}}}]}
                        }}}),
                    }],
                    reasoning_effort: None,
                    parameters: haarness_core::RequestParameters::default(),
                    output_schema: Some(json!({
                        "type":"object",
                        "properties":{"count":{"type":"integer"}, "agent":{"type":["string","null"]}, "kind":{"const":"cron"}},
                        "required":["count"], "additionalProperties":false
                    })),
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let events = stream.by_ref().collect::<Vec<_>>().await;
        assert!(events.into_iter().any(
            |event| matches!(event.unwrap(), ProviderEvent::StructuredOutput(value) if value == json!({"count": 4}))
        ));
        let requests = state.0.lock();
        assert_eq!(
            requests[0]["toolConfig"]["functionCallingConfig"]["mode"],
            "ANY"
        );
        // Gemini rejects this array bound under forced calling; other bounds stay.
        let fields = &requests[0]["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"]["properties"]
            ["fields"];
        assert!(fields.get("maxItems").is_none());
        assert_eq!(fields["minItems"], 1);
        assert_eq!(
            fields["items"]["anyOf"][0]["properties"]["value"]["maxLength"],
            2048
        );
        let declaration = requests[0]["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "StructuredOutput")
            .unwrap();
        assert_eq!(declaration["parametersJsonSchema"]["required"][0], "count");
        assert!(declaration.get("parameters").is_none());
        assert_eq!(
            declaration["parametersJsonSchema"]["properties"]["agent"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            declaration["parametersJsonSchema"]["properties"]["kind"]["const"],
            "cron"
        );
        assert_eq!(
            declaration["parametersJsonSchema"]["additionalProperties"],
            false
        );
    }

    #[test]
    fn gemini_three_and_later_think_at_a_level_and_four_has_no_minimal() {
        for (id, level, efforts) in [
            (
                "gemini-2.5-flash",
                false,
                &["minimal", "low", "medium", "high"][..],
            ),
            ("gemini-2.5-pro", false, &["low", "high"]),
            (
                "gemini-flash-latest",
                false,
                &["minimal", "low", "medium", "high"],
            ),
            (
                "gemini-3-flash-preview",
                true,
                &["minimal", "low", "medium", "high"],
            ),
            ("gemini-3.8-flash", true, &["low", "medium", "high"]),
            ("gemini-4-argon", true, &["low", "medium", "high"]),
            ("gemini-4-carbon", true, &["low", "medium", "high"]),
            ("gemini-4-neon", true, &["low", "medium", "high", "xhigh"]),
            (
                "gemini-helium",
                true,
                &["minimal", "low", "medium", "high", "xhigh"],
            ),
            (
                "models/gemini-4-helium",
                true,
                &["minimal", "low", "medium", "high", "xhigh"],
            ),
            (
                "models/gemini-4-hydrogen",
                true,
                &["low", "medium", "high", "xhigh"],
            ),
            (
                "gemini-4.1-hydrogen",
                true,
                &["low", "medium", "high", "xhigh"],
            ),
            ("gemini-4.1-flash", true, &["low", "medium", "high"]),
            ("models/gemini-12-pro", true, &["low", "medium", "high"]),
        ] {
            assert_eq!(uses_thinking_level(id), level, "{id}");
            assert_eq!(gemini_reasoning_efforts(id), efforts, "{id}");
        }
        // A model Gemini's list returns before the catalog knows it.
        let argon = discovered_model(&json!({
            "name": "models/gemini-4-argon",
            "supportedGenerationMethods": ["generateContent"],
            "thinking": true
        }))
        .unwrap();
        assert_eq!(argon.reasoning_efforts, ["low", "medium", "high"]);
    }

    #[test]
    fn a_thinking_budget_leaves_at_least_half_the_output_limit_for_the_answer() {
        let budget = |model: &str, effort: &str, limit: Option<u64>| {
            thinking_config(model, effort, limit).map(|config| config["thinkingBudget"].clone())
        };
        // Without a limit, as before.
        assert_eq!(budget("gemini-2.5-pro", "low", None), Some(json!(2048)));
        assert_eq!(
            budget("gemini-2.5-flash", "high", None),
            Some(json!(24_576))
        );
        // Half of the limit at most.
        assert_eq!(
            budget("gemini-2.5-pro", "low", Some(2048)),
            Some(json!(1024))
        );
        assert_eq!(
            budget("gemini-2.5-flash", "high", Some(8192)),
            Some(json!(4096))
        );
        assert_eq!(
            budget("gemini-2.5-flash", "low", Some(32_000)),
            Some(json!(2048))
        );
        // Thinking that was asked for stays on: 2.5 Flash keeps a positive
        // budget under the same review limit.
        assert_eq!(
            budget("gemini-2.5-flash", "low", Some(2048)),
            Some(json!(1024))
        );
        assert_eq!(
            budget("gemini-2.5-flash-lite", "low", Some(2048)),
            Some(json!(1024))
        );
        // Below a model's least: 2.5 Pro thinks its 128, and a model that can
        // stop thinking stops rather than take more than half the limit.
        assert_eq!(budget("gemini-2.5-pro", "low", Some(100)), Some(json!(128)));
        assert_eq!(
            budget("gemini-2.5-flash-lite", "low", Some(600)),
            Some(json!(0))
        );
        assert_eq!(budget("gemini-2.5-flash", "low", Some(1)), Some(json!(0)));
        assert_eq!(budget("gemini-2.5-pro", "low", Some(0)), Some(json!(2048)));
        // Thinking asked off stays as it was.
        assert_eq!(
            budget("gemini-2.5-flash", "minimal", Some(2048)),
            Some(json!(0))
        );
        assert_eq!(
            budget("gemini-2.5-pro", "minimal", Some(2048)),
            Some(json!(128))
        );
        assert_eq!(budget("gemini-flash-latest", "minimal", Some(2048)), None);
        // Gemini 3 and later think at a level, which a limit leaves alone.
        assert_eq!(
            thinking_config("gemini-3-flash-preview", "minimal", Some(2048)),
            Some(json!({"thinkingLevel": "minimal", "includeThoughts": true}))
        );
    }

    #[test]
    fn neon_and_hydrogen_think_at_xhigh_and_the_other_gemini_4_models_at_high() {
        let level = |model: &str, effort: &str| {
            thinking_config(model, effort, None).unwrap()["thinkingLevel"].clone()
        };
        for model in ["gemini-4-neon", "gemini-4-hydrogen"] {
            assert_eq!(level(model, "xhigh"), "xhigh", "{model}");
            assert_eq!(level(model, "max"), "xhigh", "{model}");
            assert_eq!(level(model, "high"), "high", "{model}");
            assert_eq!(level(model, "minimal"), "low", "{model}");
        }
        // Argon and Carbon answer `xhigh` with a 400.
        for model in ["gemini-4-carbon", "gemini-4-argon", "gemini-3.8-flash"] {
            assert_eq!(level(model, "xhigh"), "high", "{model}");
            assert_eq!(level(model, "max"), "high", "{model}");
            assert_eq!(level(model, "none"), "low", "{model}");
        }
        // Helium, named without a version, thinks at a level, from minimal
        // to xhigh, rather than within a token budget.
        for model in ["gemini-helium", "gemini-4-helium"] {
            assert_eq!(level(model, "none"), "minimal", "{model}");
            assert_eq!(level(model, "max"), "xhigh", "{model}");
            assert_eq!(level(model, "medium"), "medium", "{model}");
        }
    }

    #[tokio::test]
    async fn a_request_without_tools_sends_no_tools_field() {
        let state = FixtureState::default();
        let router = Router::new()
            .route(
                "/models/gemini-3.8-flash:streamGenerateContent",
                post(structured_content),
            )
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = GeminiProvider::for_test(format!("http://{address}"));
        // What compacting a chat asks: a summary, with no tools to call.
        provider
            .stream(
                ProviderRequest {
                    model: "gemini-3.8-flash".into(),
                    system: "summarize".into(),
                    messages: vec![ProviderMessage::Text {
                        role: "user".into(),
                        content: "summarize the chat".into(),
                    }],
                    tools: vec![],
                    reasoning_effort: None,
                    parameters: haarness_core::RequestParameters::default(),
                    output_schema: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert!(state.0.lock()[0].get("tools").is_none());
    }

    #[tokio::test]
    async fn a_short_verdict_under_a_small_limit_keeps_room_after_thinking() {
        let state = FixtureState::default();
        let router = Router::new()
            .route(
                "/models/gemini-2.5-pro:streamGenerateContent",
                post(structured_content),
            )
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = GeminiProvider::for_test(format!("http://{address}"));
        // What Auto's reviewer asks of Gemini 2.5 Pro.
        let events = provider
            .stream(
                ProviderRequest {
                    model: "gemini-2.5-pro".into(),
                    system: "review".into(),
                    messages: vec![ProviderMessage::Text {
                        role: "user".into(),
                        content: "rm -rf build".into(),
                    }],
                    tools: vec![],
                    reasoning_effort: Some("low".into()),
                    parameters: haarness_core::RequestParameters {
                        max_output_tokens: Some(2048),
                        ..haarness_core::RequestParameters::default()
                    },
                    output_schema: Some(json!({
                        "type":"object",
                        "properties":{"count":{"type":"integer"}},
                        "required":["count"]
                    })),
                },
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert!(events.into_iter().any(
            |event| matches!(event.unwrap(), ProviderEvent::StructuredOutput(value) if value == json!({"count": 4}))
        ));
        let requests = state.0.lock();
        assert_eq!(
            requests[0]["generationConfig"],
            json!({
                "thinkingConfig": {"thinkingBudget": 1024, "includeThoughts": true},
                "maxOutputTokens": 2048
            })
        );
    }

    #[tokio::test]
    async fn a_dropped_call_after_a_valid_one_streams_the_call_then_an_incomplete_finish() {
        let state = FixtureState::default();
        let router = Router::new()
            .route(
                "/models/gemini-4-argon:streamGenerateContent",
                post(malformed_call),
            )
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = GeminiProvider::for_test(format!("http://{address}"));
        let events = provider
            .stream(
                ProviderRequest {
                    model: "gemini-4-argon".into(),
                    system: "test".into(),
                    messages: vec![ProviderMessage::Text {
                        role: "user".into(),
                        content: "read both".into(),
                    }],
                    tools: vec![],
                    reasoning_effort: Some("minimal".into()),
                    parameters: haarness_core::RequestParameters::default(),
                    output_schema: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(&events[0], ProviderEvent::ToolCall { name, .. } if name == "read"));
        let Some(ProviderEvent::Finished { reason }) = events.last() else {
            panic!("{events:?}");
        };
        assert!(ProviderEvent::dropped_tool_call(reason));
        assert!(matches!(
            ProviderEvent::finish_error(reason),
            Some(haarness_core::CoreError::ProviderIncomplete(_))
        ));
        // Gemini 4 has no `minimal` and no thinking budget.
        assert_eq!(
            state.0.lock()[0]["generationConfig"]["thinkingConfig"],
            json!({"thinkingLevel": "low", "includeThoughts": true})
        );
    }

    #[test]
    fn model_api_metadata_is_used_and_media_only_models_are_hidden() {
        let info = discovered_model(&json!({
            "name": "models/gemini-future-4-flash",
            "displayName": "Gemini Future 4 Flash",
            "inputTokenLimit": 2_097_152,
            "outputTokenLimit": 131_072,
            "supportedGenerationMethods": ["generateContent"],
            "thinking": true
        }))
        .unwrap();
        assert_eq!(info.display_name, "Gemini Future 4 Flash");
        assert_eq!(info.context_window, Some(2_097_152));
        assert_eq!(info.max_output_tokens, Some(131_072));
        assert!(info.reasoning);
        for id in [
            "gemini-omni-1.1-flash",
            "gemini-3.5-transcribe",
            "gemini-nano-banana-2.1",
            "gemini-3.8-flash-lite-tts",
            "gemini-3.8-live",
            "gemini-robotics-er-2-preview",
            "gemini-2.5-computer-use-preview-10-2025",
            "lyria-3.5",
            "lyria-3-pro-preview",
            "antigravity-preview-latest",
            "antigravity-preview-09-2026",
            "deep-research-max-preview-04-2026",
        ] {
            assert!(discovered_model(&json!({"name":format!("models/{id}"),"supportedGenerationMethods":["generateContent"]})).is_none());
        }
        let plain = discovered_model(&json!({"name":"models/gemini-future-plain","supportedGenerationMethods":["generateContent"],"thinking":false})).unwrap();
        assert!(!plain.reasoning);
        assert!(plain.reasoning_efforts.is_empty());

        assert!(
            discovered_model(&json!({
                "name": "models/gemini-3.1-flash-image",
                "supportedGenerationMethods": ["generateContent"]
            }))
            .is_none()
        );
    }

    #[test]
    fn discovery_trusts_generation_methods_over_the_model_name() {
        let entry = |id: &str, method: &str| json!({"name": format!("models/{id}"), "supportedGenerationMethods": [method]});
        // A chat model is offered whatever it is called.
        for id in [
            "company-flash",
            "gemini-3.8-flash-delivery",
            "gemini-imagination-5",
        ] {
            assert_eq!(
                discovered_model(&entry(id, "generateContent")).map(|model| model.id),
                Some(id.to_owned())
            );
        }
        assert!(discovered_model(&entry("text-embedding-005", "embedContent")).is_none());
        assert!(discovered_model(&entry("gemma-3-27b-it", "generateContent")).is_none());
    }

    #[tokio::test]
    async fn an_unknown_new_gemini_model_appears_and_a_dropped_one_goes() {
        async fn list() -> Json<Value> {
            Json(json!({"models": [
                {"name": "models/gemini-5-pro", "supportedGenerationMethods": ["generateContent"], "thinking": true},
                {"name": "models/gemini-3.9-flash", "supportedGenerationMethods": ["generateContent"], "thinking": true}
            ]}))
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/models", axum::routing::get(list)),
            )
            .await
            .unwrap()
        });
        let provider = GeminiProvider::for_test(format!("http://{address}"));
        assert!(
            provider
                .info()
                .models
                .iter()
                .any(|model| model.id == "gemini-4-carbon")
        );
        provider.refresh_models(true).await;
        let models = provider.info().models;
        let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
        // The newest Flash leads, so a new connection starts on it.
        assert_eq!(ids, ["gemini-3.9-flash", "gemini-5-pro"]);
        for model in &models {
            assert!(model.reasoning && model.tools, "{}", model.id);
            assert_eq!(
                model.reasoning_efforts,
                ["low", "medium", "high"],
                "{}",
                model.id
            );
            assert!(model.pricing.is_none(), "{}", model.id);
        }
    }

    #[test]
    fn returns_thought_signatures_on_function_call_history() {
        let contents = gemini_contents(vec![ProviderMessage::ToolCall {
            call_id: "call_1".into(),
            name: "list".into(),
            arguments: json!({"path": "."}),
            provider_metadata: json!({"thoughtSignature": "opaque-signature"}),
        }])
        .unwrap();

        assert_eq!(
            contents[0]["parts"][0]["thoughtSignature"],
            "opaque-signature"
        );
        assert_eq!(contents[0]["parts"][0]["functionCall"]["name"], "list");
    }

    #[test]
    fn serializes_document_media_and_tool_result_attachments() {
        let contents = gemini_contents(vec![
            ProviderMessage::Media {
                role: "user".into(),
                content: "Compare these".into(),
                attachments: vec![
                    "data:image/png;base64,iVBORw0KGgo=".into(),
                    "data:application/pdf;name=report.pdf;base64,JVBERi0xLjQK".into(),
                    "data:audio/mpeg;name=meeting.mp3;base64,SUQz".into(),
                    "data:video/mp4;base64,AAAAIGZ0eXA=".into(),
                ],
            },
            ProviderMessage::ToolResult {
                call_id: "read-1".into(),
                name: "read".into(),
                output: "PDF read successfully".into(),
                is_error: false,
                attachments: vec!["data:application/pdf;name=tool.pdf;base64,JVBERi0xLjQK".into()],
            },
        ])
        .unwrap();

        assert_eq!(contents[0]["parts"][0]["text"], "Compare these");
        assert_eq!(
            contents[0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
        assert_eq!(
            contents[0]["parts"][2]["inlineData"]["mimeType"],
            "application/pdf"
        );
        assert_eq!(
            contents[0]["parts"][3]["inlineData"]["mimeType"],
            "audio/mpeg"
        );
        assert_eq!(
            contents[0]["parts"][4]["inlineData"]["mimeType"],
            "video/mp4"
        );
        assert_eq!(
            contents[0]["parts"][5]["functionResponse"]["response"]["content"],
            "PDF read successfully"
        );
        assert!(contents[0]["parts"][5]["functionResponse"]["parts"].is_null());
        assert_eq!(
            contents[0]["parts"][6]["inlineData"]["mimeType"],
            "application/pdf"
        );
    }

    #[test]
    fn a_message_after_tool_results_starts_its_own_content() {
        let call = |id: &str| ProviderMessage::ToolCall {
            call_id: id.into(),
            name: "bash".into(),
            arguments: json!({"command": "sleep 30"}),
            provider_metadata: Value::Null,
        };
        let result = |id: &str| ProviderMessage::ToolResult {
            call_id: id.into(),
            name: "bash".into(),
            output: "operation cancelled".into(),
            is_error: true,
            attachments: Vec::new(),
        };
        let contents = gemini_contents(vec![
            ProviderMessage::Text {
                role: "user".into(),
                content: "run it twice".into(),
            },
            call("a"),
            call("b"),
            result("a"),
            result("b"),
            ProviderMessage::Text {
                role: "user".into(),
                content: "Reply with exactly: still here".into(),
            },
        ])
        .unwrap();

        let roles: Vec<_> = contents
            .iter()
            .map(|c| c["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["user", "model", "user", "user"]);
        // Parallel calls and their results stay together.
        assert_eq!(contents[1]["parts"].as_array().unwrap().len(), 2);
        assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 2);
        assert!(contents[2]["parts"][1]["functionResponse"].is_object());
        assert_eq!(
            contents[3]["parts"],
            json!([{"text": "Reply with exactly: still here"}])
        );
    }

    #[test]
    fn a_photo_sent_without_text_has_no_blank_text_part() {
        let contents = gemini_contents(vec![ProviderMessage::Media {
            role: "user".into(),
            content: " \n".into(),
            attachments: vec!["data:image/png;base64,iVBORw0KGgo=".into()],
        }])
        .unwrap();
        let parts = contents[0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 1, "{parts:?}");
        assert_eq!(parts[0]["inlineData"]["mimeType"], "image/png");
    }

    /// Gemini 3 and later refuse a current-turn call without its thought
    /// signature ("Function call is missing a thought_signature"), as a
    /// side question's parallel calls replayed one by one had: each unsigned
    /// first call of a model content carries the signature Google takes in
    /// place of a lost one; the model's own signatures stay.
    #[test]
    fn unsigned_calls_carry_the_signature_google_takes_for_a_lost_one() {
        let call = |id: &str, signature: Option<&str>| ProviderMessage::ToolCall {
            call_id: id.into(),
            name: "read".into(),
            arguments: json!({"path": "a.txt"}),
            provider_metadata: signature.map_or(
                Value::Null,
                |signature| json!({"thoughtSignature": signature}),
            ),
        };
        let result = |id: &str| ProviderMessage::ToolResult {
            call_id: id.into(),
            name: "read".into(),
            output: "banana".into(),
            is_error: false,
            attachments: Vec::new(),
        };
        let history = || {
            vec![
                ProviderMessage::Text {
                    role: "user".into(),
                    content: "read both".into(),
                },
                call("a", Some("sig-a")),
                result("a"),
                call("b", None),
                result("b"),
                call("c", Some("sig-c")),
                call("d", None),
                result("c"),
                result("d"),
            ]
        };
        let signatures = |contents: &[Value]| -> Vec<Value> {
            contents
                .iter()
                .filter(|content| content["role"] == "model")
                .flat_map(|content| content["parts"].as_array().unwrap().clone())
                .map(|part| part["thoughtSignature"].clone())
                .collect()
        };
        for model in [
            "gemini-4-argon",
            "gemini-3.8-flash",
            "models/gemini-flash-latest",
        ] {
            let mut contents = gemini_contents(history()).unwrap();
            sign_unsigned_calls(&mut contents, model);
            assert_eq!(
                signatures(&contents),
                [
                    json!("sig-a"),
                    json!("skip_thought_signature_validator"),
                    json!("sig-c"),
                    Value::Null
                ],
                "{model}"
            );
        }
        // Gemini 2.5 checks no signatures.
        let mut contents = gemini_contents(history()).unwrap();
        sign_unsigned_calls(&mut contents, "gemini-2.5-flash");
        assert_eq!(
            signatures(&contents),
            [json!("sig-a"), Value::Null, json!("sig-c"), Value::Null]
        );
    }

    /// An MCP tool whose schema Gemini refuses failed every request of the
    /// chat that loaded it, on every Gemini model: it is sent in the shape
    /// Gemini takes.
    #[tokio::test]
    async fn tool_schemas_are_sent_in_the_shape_gemini_takes() {
        let state = FixtureState::default();
        let router = Router::new()
            .route(
                "/models/gemini-3.8-flash:streamGenerateContent",
                post(structured_content),
            )
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let provider = GeminiProvider::for_test(format!("http://{address}"));
        provider
            .stream(
                ProviderRequest {
                    model: "gemini-3.8-flash".into(),
                    system: "test".into(),
                    messages: vec![ProviderMessage::Text {
                        role: "user".into(),
                        content: "look it up".into(),
                    }],
                    tools: vec![haarness_core::ToolDefinition {
                        name: "mcp__glossary__lookup".into(),
                        description: "Look up a word".into(),
                        input_schema: json!({"type":"object","properties":{
                            "word":{"type":"string"},
                            "score":{"type":"number","minimum":0,"exclusiveMinimum":true}
                        },"required":["word","language"]}),
                    }],
                    reasoning_effort: None,
                    parameters: haarness_core::RequestParameters::default(),
                    output_schema: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            state.0.lock()[0]["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
            json!({"type":"object","properties":{
                "word":{"type":"string"},
                "score":{"type":"number","exclusiveMinimum":0},
                "language":{}
            },"required":["word","language"]})
        );
    }
}

//! Wire-format backends for Gemini REST v1beta and OpenAI-compatible APIs (Groq, NIM, OpenRouter).

use crate::prompt::{gemini_tools_json_for_mode, openai_tools_json_for_mode};
use crate::quota::{QuotaTracker, RateLimitHeaders};
use crate::types::{scrub_secret, ApiKey, ConnectorError, ModelInfo, Provider, ToolCall};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use exec_core::types::Mode;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Response from a single-tool-call turn.
pub(crate) struct ToolTurnResponse {
    pub tool_calls: Vec<ToolCall>,
    pub raw_text: Option<String>,
}

/// Note appended when a screenshot turn must fall back to a text-only model.
pub const SCREENSHOT_OMITTED_NOTE: &str =
    "[Screenshot omitted: active backup model is text-only; rely on SCREEN controls or ask_user]";

/// Request parameters for a single-tool-call turn.
pub(crate) struct ToolRequest<'a> {
    pub system: &'a str,
    pub user_text: &'a str,
    pub mode: Mode,
    pub image_png: Option<&'a [u8]>,
    pub allow_vision: bool,
    pub reminder: Option<&'a str>,
    pub timeout: Duration,
    pub quota: Option<&'a QuotaTracker>,
}

/// Wire-format abstraction cleanly separating Gemini REST from OpenAI-compatible endpoints.
pub(crate) trait ProviderBackend: Send + Sync {
    fn list_models<'a>(
        &'a self,
        client: &'a Client,
        api_key: &'a ApiKey,
    ) -> BoxFuture<'a, Result<Vec<ModelInfo>, ConnectorError>>;

    fn chat_once<'a>(
        &'a self,
        client: &'a Client,
        model: &'a str,
        api_key: &'a ApiKey,
        system: Option<&'a str>,
        prompt: &'a str,
        quota: Option<&'a QuotaTracker>,
    ) -> BoxFuture<'a, Result<String, ConnectorError>>;

    fn request_tool_call<'a>(
        &'a self,
        client: &'a Client,
        model: &'a str,
        api_key: &'a ApiKey,
        req: ToolRequest<'a>,
    ) -> BoxFuture<'a, Result<ToolTurnResponse, ConnectorError>>;
}

fn ensure_non_empty_key(api_key: &ApiKey) -> Result<(), ConnectorError> {
    if api_key.is_empty() {
        return Err(ConnectorError::InvalidKey("API key is empty".into()));
    }
    Ok(())
}

fn parse_duration_number_ms(text: &str) -> Option<u64> {
    let trimmed = text.trim_start();
    let num_end = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    if num_end == 0 {
        return None;
    }
    let val: f64 = trimmed[..num_end].parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let unit = trimmed[num_end..]
        .trim_start()
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let ms = match unit.as_str() {
        "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => val,
        "m" | "min" | "mins" | "minute" | "minutes" => val * 60_000.0,
        "" | "s" | "sec" | "secs" | "second" | "seconds" => val * 1_000.0,
        _ => val * 1_000.0,
    };
    Some(ms.ceil() as u64)
}

/// Parse a `Retry-After` HTTP header (integer or fractional seconds) or provider
/// error text such as `"Please try again in 1.7025s"` into a [`Duration`].
pub(crate) fn parse_retry_after_duration(header: Option<&str>, message: &str) -> Option<Duration> {
    if let Some(h) = header {
        if let Ok(secs) = h.trim().parse::<f64>() {
            if secs.is_finite() && secs >= 0.0 {
                return Some(Duration::from_millis((secs * 1_000.0).ceil() as u64));
            }
        }
    }
    let lower = message.to_ascii_lowercase();
    for needle in ["try again in ", "retry in ", "retry after "] {
        if let Some(pos) = lower.find(needle) {
            let tail = &lower[pos + needle.len()..];
            if let Some(ms) = parse_duration_number_ms(tail) {
                return Some(Duration::from_millis(ms));
            }
        }
    }
    None
}

fn parse_retry_after(header: Option<&str>, message: &str) -> (Option<u64>, Option<u64>) {
    match parse_retry_after_duration(header, message) {
        Some(d) => {
            let ms = d.as_millis() as u64;
            let secs = ms.div_ceil(1_000);
            (Some(secs), Some(ms))
        }
        None => (None, None),
    }
}

fn extract_error_message(body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
        {
            return msg.to_string();
        }
        if let Some(msg) = val.get("message").and_then(Value::as_str) {
            return msg.to_string();
        }
    }
    let trimmed = body.trim();
    if trimmed.chars().count() > 240 {
        let mut s: String = trimmed.chars().take(237).collect();
        s.push_str("...");
        s
    } else {
        trimmed.to_string()
    }
}

fn is_zero_quota_error(message: &str, body: &str) -> bool {
    let lower_msg = message.to_lowercase();
    let lower_body = body.to_lowercase();
    lower_msg.contains("limit: 0")
        || lower_msg.contains("limit:0")
        || lower_body.contains("limit: 0")
        || lower_body.contains("\"quota_limit_value\":\"0\"")
        || lower_body.contains("\"quota_limit_value\": \"0\"")
}

fn map_http_error(
    provider: Provider,
    status: StatusCode,
    retry_after: Option<&str>,
    body: &str,
    api_key: &ApiKey,
    is_model_call: bool,
) -> ConnectorError {
    let raw_msg = extract_error_message(body);
    let message = scrub_secret(&raw_msg, api_key);
    let lower = message.to_lowercase();
    let lower_body = body.to_lowercase();

    if status == StatusCode::FORBIDDEN && provider == Provider::NvidiaNim && is_model_call {
        return ConnectorError::ModelUnavailable {
            provider,
            message: format!("model access denied on NVIDIA NIM (HTTP 403): {message}"),
        };
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return ConnectorError::InvalidKey(format!(
            "{provider} rejected the API key (HTTP {}): {message}",
            status.as_u16()
        ));
    }
    if status == StatusCode::BAD_REQUEST {
        if provider == Provider::Gemini
            && (lower.contains("api key")
                || lower.contains("api_key_invalid")
                || body.contains("API_KEY_INVALID"))
        {
            return ConnectorError::InvalidKey(format!(
                "{provider} rejected the API key: {message}"
            ));
        }
        if lower.contains("\"tool calling\" is not supported")
            || lower.contains("tool calling is not supported")
            || lower.contains("does not support tools")
            || lower.contains("tools are not supported")
            || lower_body.contains("\"tool calling\" is not supported")
            || lower_body.contains("does not support tools")
        {
            return ConnectorError::ModelUnavailable {
                provider,
                message: format!("model does not support tool calling: {message}"),
            };
        }
        if lower.contains("tool_use_failed")
            || lower.contains("tool choice is required")
            || lower.contains("did not call a tool")
            || lower.contains("tool call validation failed")
            || lower.contains("not in request.tools")
            || lower_body.contains("tool_use_failed")
            || lower_body.contains("tool choice is required")
            || lower_body.contains("did not call a tool")
            || lower_body.contains("tool call validation failed")
            || lower_body.contains("not in request.tools")
        {
            return ConnectorError::MalformedToolCall { provider, message };
        }
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        if provider == Provider::Gemini && is_zero_quota_error(&message, body) {
            return ConnectorError::ModelUnavailable {
                provider,
                message: format!("This model requires a paid tier on your API key ({message})"),
            };
        }
        let (retry_after_secs, retry_after_ms) = parse_retry_after(retry_after, &message);
        return ConnectorError::RateLimited {
            provider,
            retry_after_secs,
            retry_after_ms,
            message,
        };
    }
    if status == StatusCode::NOT_FOUND {
        return ConnectorError::ModelUnavailable { provider, message };
    }
    if matches!(status.as_u16(), 500 | 502 | 503 | 504 | 529) {
        return ConnectorError::ServiceUnavailable {
            provider,
            status: status.as_u16(),
            message,
        };
    }
    ConnectorError::BadResponse(format!("{provider} HTTP {}: {message}", status.as_u16()))
}

pub(crate) fn format_error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = vec![err.to_string()];
    let mut current = err.source();
    while let Some(src) = current {
        let s = src.to_string();
        if !s.is_empty() && parts.last().map(String::as_str) != Some(s.as_str()) {
            parts.push(s);
        }
        current = src.source();
    }
    parts.join(" -> ")
}

pub(crate) fn format_reqwest_cause(err: &reqwest::Error, api_key: &ApiKey) -> String {
    let mut tags = Vec::new();
    if err.is_timeout() {
        tags.push("timeout");
    }
    if err.is_connect() {
        tags.push("connect");
    }
    if err.is_request() {
        tags.push("request");
    }
    let chain = format_error_chain(err);
    let combined = if tags.is_empty() {
        chain
    } else {
        format!("[{}] {}", tags.join(","), chain)
    };
    scrub_secret(&combined, api_key)
}

fn is_stale_connection_error(err: &reqwest::Error) -> bool {
    if err.is_timeout() || err.is_connect() {
        return false;
    }
    let chain = format_error_chain(err).to_lowercase();
    chain.contains("connection closed")
        || chain.contains("closed before message completed")
        || chain.contains("incomplete message")
        || chain.contains("broken pipe")
        || chain.contains("connection reset")
        || chain.contains("reset by peer")
        || chain.contains("stream closed")
        || chain.contains("goaway")
        || chain.contains("unexpected eof")
        || chain.contains("channel closed")
}

fn map_reqwest_error(err: reqwest::Error, api_key: &ApiKey) -> ConnectorError {
    ConnectorError::Network(format_reqwest_cause(&err, api_key))
}

async fn send_with_stale_retry<F>(
    build: F,
    api_key: &ApiKey,
) -> Result<(StatusCode, Option<String>, RateLimitHeaders, String), ConnectorError>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    for attempt in 0..2 {
        match build().send().await {
            Ok(resp) => {
                let status = resp.status();
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let rate_limits = RateLimitHeaders::from_header_map(resp.headers());
                match resp.text().await {
                    Ok(body) => return Ok((status, retry_after, rate_limits, body)),
                    Err(err) if attempt == 0 && is_stale_connection_error(&err) => continue,
                    Err(err) => return Err(map_reqwest_error(err, api_key)),
                }
            }
            Err(err) if attempt == 0 && is_stale_connection_error(&err) => continue,
            Err(err) => return Err(map_reqwest_error(err, api_key)),
        }
    }
    Err(ConnectorError::Network(
        "request failed after stale-connection retry".into(),
    ))
}

fn is_gemini_4_model(model_id: &str) -> bool {
    let lower = model_id.to_lowercase();
    lower.starts_with("gemini-4-") || lower == "gemini-helium"
}

fn apply_gemini_generation_config(payload: &mut Value, model_id: &str) {
    let lower = model_id.to_lowercase();
    if is_gemini_4_model(&lower) {
        // Gemini Helium supports `minimal`; other Gemini 4 variants require at least `low`.
        // Omit temperature (let Gemini 4 use native default) and keep output headroom.
        let level = if lower == "gemini-4-helium" || lower == "gemini-helium" {
            "minimal"
        } else {
            "low"
        };
        payload["generationConfig"] = json!({
            "thinkingConfig": { "thinkingLevel": level },
            "maxOutputTokens": 2048
        });
    } else if lower.starts_with("gemini-2.5-flash") {
        // Gemini 2.5 Flash / Flash-Lite support disabling thinking with budget 0 for lowest latency.
        payload["generationConfig"] = json!({
            "thinkingConfig": { "thinkingBudget": 0 },
            "maxOutputTokens": 1024
        });
    } else if lower.starts_with("gemini-3.") && lower.contains("flash") {
        // 3.7/3.8 Flash reject `minimal`; earlier 3.x Flash models accept it (400 retries without thinkingConfig).
        let level = if lower.starts_with("gemini-3.7-") || lower.starts_with("gemini-3.8-") {
            "low"
        } else {
            "minimal"
        };
        payload["generationConfig"] = json!({
            "thinkingConfig": { "thinkingLevel": level },
            "maxOutputTokens": 1024
        });
    }
}

fn is_thinking_config_400(err: &ConnectorError) -> bool {
    match err {
        ConnectorError::BadResponse(msg) => {
            let lower = msg.to_lowercase();
            lower.contains("http 400")
                && (lower.contains("thinkingconfig")
                    || lower.contains("thinkinglevel")
                    || lower.contains("thinkingbudget")
                    || lower.contains("thinking_level")
                    || lower.contains("thinking_budget")
                    || lower.contains("thinking level"))
        }
        _ => false,
    }
}

fn is_thought_part(part: &Value) -> bool {
    part.get("thought").and_then(Value::as_bool) == Some(true)
}

fn normalize_gemini_model_id(raw: &str) -> String {
    raw.strip_prefix("models/").unwrap_or(raw).to_string()
}

fn is_usable_gemini_model(id: &str, methods: &[String]) -> bool {
    if !methods.iter().any(|m| m == "generateContent") {
        return false;
    }
    let lower = id.to_lowercase();
    // Exclude specialized agents and Interactions-API-only models (e.g. antigravity-*).
    if !(lower.starts_with("gemini-") || lower.starts_with("gemma-")) {
        return false;
    }
    const EXCLUDE: &[&str] = &[
        "embedding",
        "embed-",
        "aqa",
        "imagen",
        "veo",
        "lyria",
        "tts",
        "native-audio",
        "-audio",
        "audio-",
        "-live",
        "live-",
        "bidi",
        "robotics",
        "computer-use",
        "deep-research",
        "-image",
        "transcribe",
        "antigravity",
        "interactions",
    ];
    !EXCLUDE.iter().any(|pat| lower.contains(pat))
}

fn parse_model_version(lower: &str) -> (u32, u32) {
    let rest = lower
        .strip_prefix("gemini-")
        .or_else(|| lower.strip_prefix("gemma-"))
        .unwrap_or(lower);
    let mut parts = rest.split('-');
    let Some(first) = parts.next() else {
        return (0, 0);
    };
    let mut nums = first.split('.');
    let major = nums.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let minor = nums.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    (major, minor)
}

fn gemini_model_rank(id: &str) -> (u8, std::cmp::Reverse<(u32, u32)>, u8, u8, String) {
    let lower = id.to_lowercase();
    let family_tier = if lower.starts_with("gemini-") {
        0
    } else if lower.starts_with("gemma-") {
        1
    } else {
        2
    };
    let version = parse_model_version(&lower);
    let stability_tier = if lower.contains("preview") || lower.contains("exp") {
        1
    } else {
        0
    };
    let variant_tier = if lower.contains("argon") {
        4
    } else if lower.contains("neon") || lower.contains("carbon") {
        3
    } else if lower.contains("lite") {
        1
    } else if lower.contains("helium") || lower.contains("hydrogen") || lower.contains("flash") {
        0
    } else {
        2
    };
    (
        family_tier,
        std::cmp::Reverse(version),
        stability_tier,
        variant_tier,
        lower,
    )
}

fn gemini_supports_vision(id: &str) -> bool {
    let lower = id.to_lowercase();
    lower.starts_with("gemini-") && !lower.contains("text-only")
}

fn is_usable_groq_model(id: &str, active: Option<bool>) -> bool {
    if active == Some(false) {
        return false;
    }
    let lower = id.to_lowercase();
    if lower.starts_with("allam-") {
        return false;
    }
    const EXCLUDE: &[&str] = &[
        "whisper",
        "speech",
        "tts",
        "guard",
        "orpheus",
        "embed",
        "moderation",
        "playai",
        "compound",
    ];
    !EXCLUDE.iter().any(|pat| lower.contains(pat))
}

fn is_usable_nvidia_model(id: &str, active: Option<bool>) -> bool {
    if active == Some(false) {
        return false;
    }
    let lower = id.to_lowercase();
    const EXCLUDE: &[&str] = &[
        "embed",
        "rerank",
        "retriever",
        "bge-",
        "e5-",
        "guard",
        "shield",
        "safety",
        "moderation",
        "reward",
        "whisper",
        "speech",
        "asr",
        "tts",
        "audio",
        "parakeet",
        "canary",
        "diffusion",
        "flux",
        "sdxl",
        "stable-diffusion",
        "cosmos",
        "ocr",
        "deplot",
    ];
    !EXCLUDE.iter().any(|pat| lower.contains(pat))
}

fn groq_model_rank(id: &str) -> (u8, String) {
    let lower = id.to_lowercase();
    let tier = if lower.contains("gpt-oss-120b") {
        0
    } else if lower.contains("gpt-oss-20b") {
        2
    } else if lower.starts_with("llama-")
        || lower.starts_with("meta-llama/")
        || lower.starts_with("openai/")
        || lower.starts_with("qwen/")
        || lower.starts_with("deepseek-")
        || lower.starts_with("mistral")
        || lower.starts_with("mixtral")
        || lower.starts_with("gemma")
    {
        1
    } else {
        3
    };
    (tier, lower)
}

fn nvidia_model_rank(id: &str) -> (u8, String) {
    let lower = id.to_lowercase();
    let is_vl = openai_supports_vision(&lower);
    let tier = if is_vl {
        // Keep heavy VL models available (especially for vision turns) but behind fast text models
        // during default text-list ordering.
        2
    } else if lower.starts_with("meta/llama-3.3")
        || lower.starts_with("meta/llama-3.1")
        || lower.starts_with("nvidia/llama-3")
        || lower.starts_with("nvidia/nemotron")
    {
        0
    } else if lower.starts_with("qwen/")
        || lower.starts_with("deepseek-ai/")
        || lower.starts_with("mistralai/")
        || lower.starts_with("google/gemma")
        || lower.starts_with("meta/")
        || lower.starts_with("nvidia/")
    {
        1
    } else {
        3
    };
    (tier, lower)
}

fn has_token(lower: &str, token: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|t| t == token)
}

fn openai_supports_vision(id: &str) -> bool {
    let lower = id.to_lowercase();
    lower.contains("vision")
        || lower.contains("multimodal")
        || lower.contains("llama-4")
        || lower.contains("scout")
        || lower.contains("maverick")
        || lower.contains("pixtral")
        || lower.contains("gpt-4o")
        || has_token(&lower, "vl")
        || has_token(&lower, "vlm")
}

/// Infer multimodal image support from provider and model ID when live metadata is absent.
pub(crate) fn infer_supports_vision(provider: Provider, model_id: &str) -> bool {
    match provider {
        Provider::Gemini => gemini_supports_vision(model_id),
        Provider::Groq | Provider::NvidiaNim => openai_supports_vision(model_id),
    }
}

/// Gemini REST v1beta backend (`generativelanguage.googleapis.com/v1beta`).
#[derive(Clone)]
pub(crate) struct GeminiBackend {
    base_url: String,
}

impl GeminiBackend {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }
}

impl ProviderBackend for GeminiBackend {
    fn list_models<'a>(
        &'a self,
        client: &'a Client,
        api_key: &'a ApiKey,
    ) -> BoxFuture<'a, Result<Vec<ModelInfo>, ConnectorError>> {
        Box::pin(async move {
            ensure_non_empty_key(api_key)?;
            let url = format!("{}/models?pageSize=200", self.base_url);
            let (status, retry_after, _rate_limits, body) = send_with_stale_retry(
                || client.get(&url).header("x-goog-api-key", api_key.expose()),
                api_key,
            )
            .await?;
            if !status.is_success() {
                return Err(map_http_error(
                    Provider::Gemini,
                    status,
                    retry_after.as_deref(),
                    &body,
                    api_key,
                    false,
                ));
            }
            let val: Value = serde_json::from_str(&body)
                .map_err(|e| ConnectorError::BadResponse(format!("invalid Gemini JSON: {e}")))?;
            let Some(models_arr) = val.get("models").and_then(Value::as_array) else {
                return Err(ConnectorError::BadResponse(
                    "Gemini /models response missing 'models' array".into(),
                ));
            };
            let mut models = Vec::new();
            for entry in models_arr {
                let Some(raw_name) = entry.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let methods: Vec<String> = entry
                    .get("supportedGenerationMethods")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let id = normalize_gemini_model_id(raw_name);
                if !is_usable_gemini_model(&id, &methods) {
                    continue;
                }
                let display_name = entry
                    .get("displayName")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_string();
                let context_window = entry.get("inputTokenLimit").and_then(Value::as_u64);
                models.push(ModelInfo {
                    supports_vision: gemini_supports_vision(&id),
                    id,
                    display_name,
                    context_window,
                });
            }
            models.sort_by_key(|m| gemini_model_rank(&m.id));
            Ok(models)
        })
    }

    fn chat_once<'a>(
        &'a self,
        client: &'a Client,
        model: &'a str,
        api_key: &'a ApiKey,
        system: Option<&'a str>,
        prompt: &'a str,
        quota: Option<&'a QuotaTracker>,
    ) -> BoxFuture<'a, Result<String, ConnectorError>> {
        Box::pin(async move {
            ensure_non_empty_key(api_key)?;
            let model_id = normalize_gemini_model_id(model);
            let url = format!("{}/models/{model_id}:generateContent", self.base_url);
            let mut payload = json!({
                "contents": [{
                    "role": "user",
                    "parts": [{ "text": prompt }]
                }]
            });
            if let Some(sys) = system {
                payload["systemInstruction"] = json!({
                    "parts": [{ "text": sys }]
                });
            }
            apply_gemini_generation_config(&mut payload, &model_id);
            let val = post_gemini(client, &model_id, &url, api_key, &payload, None, quota).await?;
            let text = extract_gemini_text(&val).ok_or_else(|| {
                ConnectorError::BadResponse("Gemini response contained no text output".into())
            })?;
            Ok(text)
        })
    }

    fn request_tool_call<'a>(
        &'a self,
        client: &'a Client,
        model: &'a str,
        api_key: &'a ApiKey,
        req: ToolRequest<'a>,
    ) -> BoxFuture<'a, Result<ToolTurnResponse, ConnectorError>> {
        Box::pin(async move {
            ensure_non_empty_key(api_key)?;
            let model_id = normalize_gemini_model_id(model);
            let url = format!("{}/models/{model_id}:generateContent", self.base_url);
            let mut parts = vec![json!({ "text": req.user_text })];
            if let Some(png) = req.image_png {
                if req.allow_vision {
                    parts.push(json!({
                        "inlineData": {
                            "mimeType": "image/png",
                            "data": BASE64.encode(png)
                        }
                    }));
                } else {
                    parts.push(json!({ "text": SCREENSHOT_OMITTED_NOTE }));
                }
            }
            if let Some(note) = req.reminder {
                parts.push(json!({ "text": note }));
            }
            let mut payload = json!({
                "systemInstruction": {
                    "parts": [{ "text": req.system }]
                },
                "contents": [{
                    "role": "user",
                    "parts": parts
                }],
                "tools": gemini_tools_json_for_mode(req.mode),
                "toolConfig": {
                    "functionCallingConfig": {
                        "mode": "ANY"
                    }
                }
            });
            apply_gemini_generation_config(&mut payload, &model_id);
            let val = post_gemini(
                client,
                &model_id,
                &url,
                api_key,
                &payload,
                Some(req.timeout),
                req.quota,
            )
            .await?;
            let mut tool_calls = Vec::new();
            if let Some(resp_parts) = val
                .get("candidates")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
                .and_then(|c| c.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for part in resp_parts {
                    if is_thought_part(part) {
                        continue;
                    }
                    if let Some(fc) = part.get("functionCall") {
                        if let Some(name) = fc.get("name").and_then(Value::as_str) {
                            let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                            tool_calls.push(ToolCall {
                                name: name.to_string(),
                                args,
                            });
                        }
                    }
                }
            }
            Ok(ToolTurnResponse {
                tool_calls,
                raw_text: extract_gemini_text(&val),
            })
        })
    }
}

async fn post_gemini_once(
    client: &Client,
    model_id: &str,
    url: &str,
    api_key: &ApiKey,
    payload: &Value,
    timeout: Option<Duration>,
    quota: Option<&QuotaTracker>,
) -> Result<Value, ConnectorError> {
    let (status, retry_after, rate_limits, body) = send_with_stale_retry(
        || {
            let mut req = client
                .post(url)
                .header("x-goog-api-key", api_key.expose())
                .json(payload);
            if let Some(t) = timeout {
                req = req.timeout(t);
            }
            req
        },
        api_key,
    )
    .await?;
    if let Some(q) = quota {
        q.record_headers(Provider::Gemini, model_id, &rate_limits);
    }
    if !status.is_success() {
        return Err(map_http_error(
            Provider::Gemini,
            status,
            retry_after.as_deref(),
            &body,
            api_key,
            true,
        ));
    }
    serde_json::from_str(&body)
        .map_err(|e| ConnectorError::BadResponse(format!("invalid Gemini JSON: {e}")))
}

async fn post_gemini(
    client: &Client,
    model_id: &str,
    url: &str,
    api_key: &ApiKey,
    payload: &Value,
    timeout: Option<Duration>,
    quota: Option<&QuotaTracker>,
) -> Result<Value, ConnectorError> {
    match post_gemini_once(client, model_id, url, api_key, payload, timeout, quota).await {
        Ok(val) => Ok(val),
        Err(err) if is_thinking_config_400(&err) => {
            let mut fallback = payload.clone();
            if let Some(cfg) = fallback
                .get_mut("generationConfig")
                .and_then(Value::as_object_mut)
            {
                cfg.remove("thinkingConfig");
            }
            post_gemini_once(client, model_id, url, api_key, &fallback, timeout, quota).await
        }
        Err(err) => Err(err),
    }
}

fn extract_gemini_text(val: &Value) -> Option<String> {
    let parts = val
        .get("candidates")
        .and_then(Value::as_array)?
        .first()?
        .get("content")?
        .get("parts")?
        .as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter(|p| !is_thought_part(p))
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join(""))
    }
}

/// OpenAI-compatible backend used by Groq (and reusable for NVIDIA NIM & OpenRouter in Step 10).
#[derive(Clone)]
pub(crate) struct OpenAiCompatBackend {
    provider: Provider,
    base_url: String,
}

impl OpenAiCompatBackend {
    pub fn new(provider: Provider, base_url: impl Into<String>) -> Self {
        Self {
            provider,
            base_url: base_url.into().trim_end_matches('/').to_string(),
        }
    }
}

impl ProviderBackend for OpenAiCompatBackend {
    fn list_models<'a>(
        &'a self,
        client: &'a Client,
        api_key: &'a ApiKey,
    ) -> BoxFuture<'a, Result<Vec<ModelInfo>, ConnectorError>> {
        Box::pin(async move {
            ensure_non_empty_key(api_key)?;
            let url = format!("{}/models", self.base_url);
            let (status, retry_after, _rate_limits, body) =
                send_with_stale_retry(|| client.get(&url).bearer_auth(api_key.expose()), api_key)
                    .await?;
            if !status.is_success() {
                return Err(map_http_error(
                    self.provider,
                    status,
                    retry_after.as_deref(),
                    &body,
                    api_key,
                    false,
                ));
            }
            let val: Value = serde_json::from_str(&body).map_err(|e| {
                ConnectorError::BadResponse(format!("invalid {} JSON: {e}", self.provider))
            })?;
            let Some(data_arr) = val.get("data").and_then(Value::as_array) else {
                return Err(ConnectorError::BadResponse(format!(
                    "{} /models response missing 'data' array",
                    self.provider
                )));
            };
            let mut models = Vec::new();
            for entry in data_arr {
                let Some(id) = entry.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let active = entry.get("active").and_then(Value::as_bool);
                let usable = match self.provider {
                    Provider::NvidiaNim => is_usable_nvidia_model(id, active),
                    _ => is_usable_groq_model(id, active),
                };
                if !usable {
                    continue;
                }
                let context_window = entry.get("context_window").and_then(Value::as_u64);
                models.push(ModelInfo {
                    id: id.to_string(),
                    display_name: id.to_string(),
                    supports_vision: openai_supports_vision(id),
                    context_window,
                });
            }
            match self.provider {
                Provider::NvidiaNim => models.sort_by_key(|m| nvidia_model_rank(&m.id)),
                _ => models.sort_by_key(|m| groq_model_rank(&m.id)),
            }
            Ok(models)
        })
    }

    fn chat_once<'a>(
        &'a self,
        client: &'a Client,
        model: &'a str,
        api_key: &'a ApiKey,
        system: Option<&'a str>,
        prompt: &'a str,
        quota: Option<&'a QuotaTracker>,
    ) -> BoxFuture<'a, Result<String, ConnectorError>> {
        Box::pin(async move {
            ensure_non_empty_key(api_key)?;
            let url = format!("{}/chat/completions", self.base_url);
            let mut messages = Vec::new();
            if let Some(sys) = system {
                messages.push(json!({ "role": "system", "content": sys }));
            }
            messages.push(json!({ "role": "user", "content": prompt }));
            let payload = json!({
                "model": model,
                "messages": messages
            });
            let val = post_openai(OpenAiPost {
                client,
                provider: self.provider,
                model,
                url: &url,
                api_key,
                payload: &payload,
                timeout: None,
                quota,
            })
            .await?;
            let text = val
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
                .and_then(|c| c.get("message"))
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ConnectorError::BadResponse(format!(
                        "{} response contained no text output",
                        self.provider
                    ))
                })?;
            Ok(text.to_string())
        })
    }

    fn request_tool_call<'a>(
        &'a self,
        client: &'a Client,
        model: &'a str,
        api_key: &'a ApiKey,
        req: ToolRequest<'a>,
    ) -> BoxFuture<'a, Result<ToolTurnResponse, ConnectorError>> {
        Box::pin(async move {
            ensure_non_empty_key(api_key)?;
            let url = format!("{}/chat/completions", self.base_url);
            let user_content = match (req.image_png, req.allow_vision) {
                (Some(png), true) => {
                    let data_url = format!("data:image/png;base64,{}", BASE64.encode(png));
                    json!([
                        { "type": "text", "text": req.user_text },
                        { "type": "image_url", "image_url": { "url": data_url } }
                    ])
                }
                (Some(_), false) => {
                    Value::String(format!("{}\n{SCREENSHOT_OMITTED_NOTE}", req.user_text))
                }
                (None, _) => Value::String(req.user_text.to_string()),
            };
            let mut messages = vec![
                json!({ "role": "system", "content": req.system }),
                json!({ "role": "user", "content": user_content }),
            ];
            if let Some(note) = req.reminder {
                messages.push(json!({ "role": "user", "content": note }));
            }
            let payload = json!({
                "model": model,
                "messages": messages,
                "tools": openai_tools_json_for_mode(req.mode),
                "tool_choice": "required",
                "parallel_tool_calls": false
            });
            let val = post_openai(OpenAiPost {
                client,
                provider: self.provider,
                model,
                url: &url,
                api_key,
                payload: &payload,
                timeout: Some(req.timeout),
                quota: req.quota,
            })
            .await?;
            let message = val
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
                .and_then(|c| c.get("message"));
            let raw_text = message
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut tool_calls = Vec::new();
            if let Some(calls) = message
                .and_then(|m| m.get("tool_calls"))
                .and_then(Value::as_array)
            {
                for call in calls {
                    let Some(func) = call.get("function") else {
                        continue;
                    };
                    let Some(name) = func.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let args_val = match func.get("arguments") {
                        Some(Value::String(s)) if s.trim().is_empty() => json!({}),
                        Some(Value::String(s)) => {
                            serde_json::from_str::<Value>(s).map_err(|e| {
                                ConnectorError::InvalidArgs(format!(
                                    "malformed JSON arguments for '{name}': {e}"
                                ))
                            })?
                        }
                        Some(Value::Object(map)) => Value::Object(map.clone()),
                        Some(Value::Null) | None => json!({}),
                        Some(other) => other.clone(),
                    };
                    tool_calls.push(ToolCall {
                        name: name.to_string(),
                        args: args_val,
                    });
                }
            }
            Ok(ToolTurnResponse {
                tool_calls,
                raw_text,
            })
        })
    }
}

struct OpenAiPost<'a> {
    client: &'a Client,
    provider: Provider,
    model: &'a str,
    url: &'a str,
    api_key: &'a ApiKey,
    payload: &'a Value,
    timeout: Option<Duration>,
    quota: Option<&'a QuotaTracker>,
}

async fn post_openai(call: OpenAiPost<'_>) -> Result<Value, ConnectorError> {
    let (status, retry_after, rate_limits, body) = send_with_stale_retry(
        || {
            let mut req = call
                .client
                .post(call.url)
                .bearer_auth(call.api_key.expose())
                .json(call.payload);
            if let Some(t) = call.timeout {
                req = req.timeout(t);
            }
            req
        },
        call.api_key,
    )
    .await?;
    if let Some(q) = call.quota {
        q.record_headers(call.provider, call.model, &rate_limits);
    }
    if !status.is_success() {
        return Err(map_http_error(
            call.provider,
            status,
            retry_after.as_deref(),
            &body,
            call.api_key,
            true,
        ));
    }
    serde_json::from_str(&body)
        .map_err(|e| ConnectorError::BadResponse(format!("invalid {} JSON: {e}", call.provider)))
}

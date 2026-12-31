//! High-level connector client and `exec_core::engine::Planner` implementation.

use crate::prompt::{
    estimate_tokens, format_outline_message, format_user_message, max_user_message_chars,
    parse_action, parse_outline_lines, OUTLINE_PROMPT, SCHEMA_AND_SYSTEM_OVERHEAD_TOKENS,
    SYSTEM_PROMPT, TOOL_RETRY_REMINDER,
};
use crate::providers::{GeminiBackend, OpenAiCompatBackend, ProviderBackend, ToolRequest};
use crate::quota::{interleave_by_provider, HeadroomVerdict, QuotaTracker};
use crate::types::{ApiKey, ConnectorError, ModelInfo, Provider, ProviderTarget};
use exec_core::engine::{Planner, Turn};
use exec_core::types::{Action, Snapshot};
use reqwest::Client;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

/// Fast-fail per-attempt timeout when another healthy backup candidate is available.
pub const PRIMARY_TIMEOUT_WITH_BACKUP: Duration = Duration::from_secs(8);
/// Per-attempt timeout when only a single candidate is configured (or on the final fallback call).
pub const SINGLE_PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum per-attempt timeout for the final healthy vision candidate (never hang on vision!).
pub const VISION_FINAL_TIMEOUT: Duration = Duration::from_secs(15);
/// Default cooldown applied to a `(provider, model)` target after Timeout / 5xx / 429.
pub const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(90);
/// Upper cap on transient provider-supplied `Retry-After` cooldown durations.
pub const MAX_CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(300);
/// Long cooldown applied to a model that hit a daily quota limit (`requests per day` or `Retry-After > 10 min`).
pub const DAILY_QUOTA_COOLDOWN: Duration = Duration::from_secs(3_600);
/// Threshold above which a `Retry-After` header is treated as a daily quota limit.
pub const DAILY_QUOTA_RETRY_AFTER_SECS: u64 = 600;
/// Maximum short `Retry-After` / cooldown duration to sleep and retry when all candidates are cooling down.
pub const SHORT_RETRY_MAX: Duration = Duration::from_secs(10);
/// Maximum number of fallback models tried per provider chain.
pub const MAX_FALLBACK_MODELS_PER_PROVIDER: usize = 10;

static RUSTLS_INIT: Once = Once::new();

fn ensure_rustls_provider() {
    RUSTLS_INIT.call_once(|| {
        // Using `ring` avoids requiring `cmake`/`nasm` (needed by `aws-lc-rs`)
        // across Linux dev and Windows MSVC builds.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Thread-safe per-`(provider, model)` circuit breaker / cooldown table.
/// Shared across `Connector` clones so failing targets are skipped immediately (0 ms).
#[derive(Clone, Default)]
pub struct CircuitBreaker {
    cooldowns: Arc<Mutex<HashMap<(Provider, String), Instant>>>,
    permanently_disabled: Arc<Mutex<HashSet<(Provider, String)>>>,
}

impl CircuitBreaker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Put `(provider, model)` into transient cooldown for `duration` (clamped at 300s).
    pub fn trip(&self, provider: Provider, model: &str, duration: Duration) {
        let clamped = duration.min(MAX_CIRCUIT_BREAKER_COOLDOWN);
        if clamped.is_zero() {
            return;
        }
        if let Ok(mut map) = self.cooldowns.lock() {
            map.insert((provider, model.to_string()), Instant::now() + clamped);
        }
    }

    /// Put `(provider, model)` into long cooldown (e.g. 1 hour for daily quota limits)
    /// without clamping to `MAX_CIRCUIT_BREAKER_COOLDOWN`.
    pub fn trip_long(&self, provider: Provider, model: &str, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        if let Ok(mut map) = self.cooldowns.lock() {
            map.insert((provider, model.to_string()), Instant::now() + duration);
        }
    }

    /// Permanently disable `(provider, model)` for the remainder of the session
    /// (e.g., HTTP 404, NVIDIA NIM 403, Gemini `limit: 0`, or unsupported tool calling).
    pub fn disable_permanently(&self, provider: Provider, model: &str) {
        let key = (provider, model.to_string());
        if let Ok(mut set) = self.permanently_disabled.lock() {
            set.insert(key.clone());
        }
        if let Ok(mut map) = self.cooldowns.lock() {
            map.remove(&key);
        }
    }

    /// Returns `true` when `(provider, model)` is permanently disabled for this session.
    pub fn is_permanently_disabled(&self, provider: Provider, model: &str) -> bool {
        self.permanently_disabled
            .lock()
            .map(|set| set.contains(&(provider, model.to_string())))
            .unwrap_or(false)
    }

    /// Clear any active temporary cooldown for `(provider, model)` after a successful response.
    pub fn record_success(&self, provider: Provider, model: &str) {
        if let Ok(mut map) = self.cooldowns.lock() {
            map.remove(&(provider, model.to_string()));
        }
    }

    /// Remaining cooldown duration if `(provider, model)` is currently in temporary cooldown.
    pub fn remaining(&self, provider: Provider, model: &str) -> Option<Duration> {
        let now = Instant::now();
        let mut map = self.cooldowns.lock().ok()?;
        let key = (provider, model.to_string());
        match map.get(&key).copied() {
            Some(until) if until > now => Some(until.duration_since(now)),
            Some(_) => {
                map.remove(&key);
                None
            }
            None => None,
        }
    }

    /// Returns `true` when `(provider, model)` is currently disabled or in cooldown.
    pub fn is_open(&self, provider: Provider, model: &str) -> bool {
        self.is_permanently_disabled(provider, model) || self.remaining(provider, model).is_some()
    }
}

/// A single concrete attempt candidate in the ordered failover chain.
#[derive(Debug, Clone)]
struct Candidate {
    provider: Provider,
    model: String,
    supports_vision: bool,
    api_key: ApiKey,
}

/// HTTP model connector using `reqwest` + `rustls` (ring) with zero hard-coded model IDs.
/// Cheaply `Clone`-able: shares the underlying `reqwest::Client` pool, circuit breaker,
/// and persistent non-secret `QuotaTracker`.
#[derive(Clone)]
pub struct Connector {
    client: Client,
    gemini: GeminiBackend,
    groq: OpenAiCompatBackend,
    nvidia_nim: OpenAiCompatBackend,
    breaker: CircuitBreaker,
    quota: QuotaTracker,
}

impl Connector {
    /// Construct a connector targeting the official Gemini, Groq, and NVIDIA NIM HTTPS endpoints,
    /// loading persistent non-secret model telemetry from `%LOCALAPPDATA%\0VR1D3\model_stats.json`.
    pub fn new() -> Result<Self, ConnectorError> {
        Self::with_base_urls_and_quota(&HashMap::new(), QuotaTracker::load_default())
    }

    /// Construct a connector with optional per-provider base URL overrides.
    ///
    /// Intended for offline `#[cfg(test)]` loopback server tests (uses pure in-memory quota state).
    pub fn with_base_urls(overrides: &HashMap<Provider, String>) -> Result<Self, ConnectorError> {
        Self::with_base_urls_and_quota(overrides, QuotaTracker::in_memory())
    }

    /// Construct a connector with explicit base URL overrides and `QuotaTracker`.
    pub fn with_base_urls_and_quota(
        overrides: &HashMap<Provider, String>,
        quota: QuotaTracker,
    ) -> Result<Self, ConnectorError> {
        ensure_rustls_provider();
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(SINGLE_PROVIDER_TIMEOUT)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_keep_alive_interval(Some(Duration::from_secs(20)))
            .http2_keep_alive_while_idle(true)
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| {
                ConnectorError::Network(format!("failed to initialize HTTP client: {e}"))
            })?;

        let gemini_url = overrides
            .get(&Provider::Gemini)
            .map(String::as_str)
            .unwrap_or_else(|| Provider::Gemini.default_base_url());
        let groq_url = overrides
            .get(&Provider::Groq)
            .map(String::as_str)
            .unwrap_or_else(|| Provider::Groq.default_base_url());
        let nvidia_url = overrides
            .get(&Provider::NvidiaNim)
            .map(String::as_str)
            .unwrap_or_else(|| Provider::NvidiaNim.default_base_url());

        Ok(Self {
            client,
            gemini: GeminiBackend::new(gemini_url),
            groq: OpenAiCompatBackend::new(Provider::Groq, groq_url),
            nvidia_nim: OpenAiCompatBackend::new(Provider::NvidiaNim, nvidia_url),
            breaker: CircuitBreaker::new(),
            quota,
        })
    }

    /// Shared per-`(provider, model)` circuit breaker.
    pub fn circuit_breaker(&self) -> &CircuitBreaker {
        &self.breaker
    }

    /// Shared live rate-limit & persistent non-secret model telemetry tracker.
    pub fn quota_tracker(&self) -> &QuotaTracker {
        &self.quota
    }

    fn backend(&self, provider: Provider) -> &dyn ProviderBackend {
        match provider {
            Provider::Gemini => &self.gemini,
            Provider::Groq => &self.groq,
            Provider::NvidiaNim => &self.nvidia_nim,
        }
    }

    /// Fetch usable chat/vision models live from the provider's `/models` endpoint.
    pub async fn list_models(
        &self,
        provider: Provider,
        api_key: &ApiKey,
    ) -> Result<Vec<ModelInfo>, ConnectorError> {
        self.backend(provider)
            .list_models(&self.client, api_key)
            .await
    }

    /// Validate an API key by querying live `/models`, returning the usable model count.
    pub async fn test_key(
        &self,
        provider: Provider,
        api_key: &ApiKey,
    ) -> Result<usize, ConnectorError> {
        let models = self.list_models(provider, api_key).await?;
        Ok(models.len())
    }

    /// Simple typed chat helper for Step 3 verification before `windows-backend` exists.
    pub async fn chat_once(
        &self,
        provider: Provider,
        model: &str,
        api_key: &ApiKey,
        prompt: &str,
    ) -> Result<String, ConnectorError> {
        if model.trim().is_empty() {
            return Err(ConnectorError::BadResponse(
                "No model selected. Refresh models and choose one first.".into(),
            ));
        }
        self.quota.record_request_sent(provider, model.trim());
        self.backend(provider)
            .chat_once(
                &self.client,
                model.trim(),
                api_key,
                None,
                prompt,
                Some(&self.quota),
            )
            .await
    }

    /// Request up to 6 short outline steps for `GOAL` from the current `SCREEN`.
    pub async fn plan_outline(
        &self,
        target: &ProviderTarget,
        goal: &str,
        screen: &Snapshot,
    ) -> Result<Vec<String>, ConnectorError> {
        let max_chars = max_user_message_chars(false);
        let user_text = format_outline_message(goal, screen, max_chars);
        let reply = self
            .backend(target.provider)
            .chat_once(
                &self.client,
                &target.model,
                &target.api_key,
                Some(OUTLINE_PROMPT),
                &user_text,
                Some(&self.quota),
            )
            .await?;
        Ok(parse_outline_lines(&reply))
    }

    /// Request exactly one validated `Action` for the given turn using the default 30s timeout.
    pub async fn plan_next_action(
        &self,
        target: &ProviderTarget,
        turn: &Turn<'_>,
    ) -> Result<Action, ConnectorError> {
        self.plan_next_action_with_timeout(target, turn, SINGLE_PROVIDER_TIMEOUT)
            .await
    }

    /// Request exactly one validated `Action` with an explicit per-attempt HTTP timeout.
    pub async fn plan_next_action_with_timeout(
        &self,
        target: &ProviderTarget,
        turn: &Turn<'_>,
        timeout: Duration,
    ) -> Result<Action, ConnectorError> {
        let has_image = turn.image.is_some();
        let model = target.model_for_turn(has_image);
        let allow_vision = has_image && target.supports_vision_for_turn(has_image);
        self.plan_next_action_for_model(
            target.provider,
            model,
            &target.api_key,
            turn,
            allow_vision,
            timeout,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn plan_next_action_for_model(
        &self,
        provider: Provider,
        model: &str,
        api_key: &ApiKey,
        turn: &Turn<'_>,
        allow_vision: bool,
        timeout: Duration,
    ) -> Result<Action, ConnectorError> {
        let send_image = if allow_vision { turn.image } else { None };
        let max_chars = max_user_message_chars(send_image.is_some());
        let user_text = format_user_message(turn, max_chars);
        let backend = self.backend(provider);

        self.quota.record_request_sent(provider, model);
        let first = backend
            .request_tool_call(
                &self.client,
                model,
                api_key,
                ToolRequest {
                    system: SYSTEM_PROMPT,
                    user_text: &user_text,
                    mode: turn.mode,
                    image_png: turn.image,
                    allow_vision,
                    reminder: None,
                    timeout,
                    quota: Some(&self.quota),
                },
            )
            .await?;

        let mut custom_reminder: Option<&'static str> = None;
        if let Some(call) = first.tool_calls.into_iter().next() {
            match parse_action(&call.name, call.args) {
                Ok(action) => return Ok(action),
                Err(ConnectorError::InvalidArgs(msg))
                    if call.name == "press_keys" && msg.contains("NEVER sentences") =>
                {
                    // Prompt the model once to immediately correct malformed `press_keys` -> `set_text`.
                    self.quota.record_tool_failure(provider, model);
                    custom_reminder = Some(
                        "Invalid press_keys argument: NEVER pass sentences to press_keys. Call set_text to type text, or press_keys with a single key/chord like 'ctrl+s'.",
                    );
                }
                Err(err) => {
                    self.quota.record_tool_failure(provider, model);
                    return Err(err);
                }
            }
        }

        // No tool call (or sentence passed to press_keys): retry once with a reminder.
        self.quota.record_request_sent(provider, model);
        let retry = backend
            .request_tool_call(
                &self.client,
                model,
                api_key,
                ToolRequest {
                    system: SYSTEM_PROMPT,
                    user_text: &user_text,
                    mode: turn.mode,
                    image_png: turn.image,
                    allow_vision,
                    reminder: Some(custom_reminder.unwrap_or(TOOL_RETRY_REMINDER)),
                    timeout,
                    quota: Some(&self.quota),
                },
            )
            .await?;

        if let Some(call) = retry.tool_calls.into_iter().next() {
            let parsed = parse_action(&call.name, call.args);
            if parsed.is_err() {
                self.quota.record_tool_failure(provider, model);
            }
            return parsed;
        }

        self.quota.record_tool_failure(provider, model);
        let detail = retry
            .raw_text
            .or(first.raw_text)
            .unwrap_or_else(|| "empty response".into());
        Err(ConnectorError::NoToolCall(detail))
    }
}

fn has_error_tag(msg: &str, tag: &str) -> bool {
    msg.strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .map(|(tags, _)| tags.split(',').any(|t| t == tag))
        .unwrap_or(false)
}

fn is_failover_error(err: &ConnectorError) -> bool {
    matches!(
        err,
        ConnectorError::RateLimited { .. }
            | ConnectorError::ServiceUnavailable { .. }
            | ConnectorError::ModelUnavailable { .. }
            | ConnectorError::MalformedToolCall { .. }
            | ConnectorError::Network(_)
    )
}

/// Returns `true` when a rate-limit error reflects a daily quota cap (`requests per day`
/// or `Retry-After > 10 minutes`) so the model is sidelined for `DAILY_QUOTA_COOLDOWN`.
pub fn is_daily_quota_error(err: &ConnectorError) -> bool {
    match err {
        ConnectorError::RateLimited {
            retry_after_secs,
            message,
            ..
        } => {
            if retry_after_secs.is_some_and(|s| s > DAILY_QUOTA_RETRY_AFTER_SECS) {
                return true;
            }
            let lower = message.to_ascii_lowercase();
            lower.contains("requests per day")
                || lower.contains("per day")
                || lower.contains("daily")
                || lower.contains("perday")
        }
        _ => false,
    }
}

fn record_error_on_breaker(
    breaker: &CircuitBreaker,
    quota: &QuotaTracker,
    provider: Provider,
    model: &str,
    err: &ConnectorError,
    default_cooldown: Duration,
) {
    match err {
        ConnectorError::ModelUnavailable { message, .. } => {
            let no_tools = message.to_lowercase().contains("tool calling");
            quota.record_unusable(provider, model, no_tools, message);
            breaker.disable_permanently(provider, model);
        }
        ConnectorError::MalformedToolCall { .. } => {
            // Retryable hallucination: decrement tool reliability score without hard-disabling.
            quota.record_tool_failure(provider, model);
        }
        ConnectorError::RateLimited { message, .. } if is_daily_quota_error(err) => {
            quota.record_daily_exhausted(provider, model, DAILY_QUOTA_COOLDOWN, message);
            breaker.trip_long(provider, model, DAILY_QUOTA_COOLDOWN);
        }
        _ => {
            if let Some(cd) = cooldown_for_error(err, default_cooldown) {
                quota.record_cooldown(provider, model, cd);
                breaker.trip(provider, model, cd);
            }
        }
    }
}

fn cooldown_for_error(err: &ConnectorError, default_cooldown: Duration) -> Option<Duration> {
    match err {
        ConnectorError::RateLimited {
            retry_after_ms,
            retry_after_secs,
            ..
        } => {
            if let Some(ms) = retry_after_ms {
                Some(
                    Duration::from_millis(*ms)
                        .clamp(Duration::from_secs(1), MAX_CIRCUIT_BREAKER_COOLDOWN),
                )
            } else if let Some(secs) = retry_after_secs {
                Some(
                    Duration::from_secs(*secs)
                        .clamp(Duration::from_secs(1), MAX_CIRCUIT_BREAKER_COOLDOWN),
                )
            } else {
                Some(default_cooldown)
            }
        }
        ConnectorError::ServiceUnavailable { .. } => Some(default_cooldown),
        ConnectorError::ModelUnavailable { .. } => Some(default_cooldown),
        ConnectorError::Network(msg) if has_error_tag(msg, "timeout") => Some(default_cooldown),
        _ => None,
    }
}

fn rate_limit_retry_after(err: &ConnectorError) -> Option<Duration> {
    match err {
        ConnectorError::RateLimited {
            retry_after_ms: Some(ms),
            ..
        } => Some(Duration::from_millis(*ms)),
        ConnectorError::RateLimited {
            retry_after_secs: Some(secs),
            ..
        } => Some(Duration::from_secs(*secs)),
        _ => None,
    }
}

fn classify_attempt_error(err: &ConnectorError) -> &'static str {
    match err {
        ConnectorError::RateLimited { .. } if is_daily_quota_error(err) => "429(daily)",
        ConnectorError::RateLimited { .. } => "429",
        ConnectorError::ServiceUnavailable { status: 500, .. } => "500",
        ConnectorError::ServiceUnavailable { status: 502, .. } => "502",
        ConnectorError::ServiceUnavailable { status: 503, .. } => "503",
        ConnectorError::ServiceUnavailable { status: 504, .. } => "504",
        ConnectorError::ServiceUnavailable { status: 529, .. } => "529",
        ConnectorError::ServiceUnavailable { .. } => "5xx",
        ConnectorError::Network(msg) if has_error_tag(msg, "timeout") => "timeout",
        ConnectorError::Network(_) => "net_err",
        ConnectorError::ModelUnavailable { .. } => "unavailable",
        ConnectorError::MalformedToolCall { .. } => "malformed_tool",
        ConnectorError::InvalidKey(_) => "auth_err",
        ConnectorError::NoToolCall(_) => "no_tool",
        ConnectorError::UnknownTool(_) => "bad_tool",
        ConnectorError::InvalidArgs(_) => "bad_args",
        ConnectorError::BadResponse(_) => "bad_resp",
    }
}

fn push_unique(out: &mut Vec<Candidate>, seen: &mut HashSet<(Provider, String)>, cand: Candidate) {
    let key = (cand.provider, cand.model.clone());
    if !cand.model.is_empty() && seen.insert(key) {
        out.push(cand);
    }
}

fn expand_provider_text_candidates(target: &ProviderTarget) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let primary_model = target.model.trim().to_string();
    push_unique(
        &mut out,
        &mut seen,
        Candidate {
            provider: target.provider,
            model: primary_model,
            supports_vision: target.supports_vision,
            api_key: target.api_key.clone(),
        },
    );
    for m in &target.fallback_models {
        if out.len() >= MAX_FALLBACK_MODELS_PER_PROVIDER {
            break;
        }
        push_unique(
            &mut out,
            &mut seen,
            Candidate {
                provider: target.provider,
                model: m.id.trim().to_string(),
                supports_vision: m.supports_vision,
                api_key: target.api_key.clone(),
            },
        );
    }
    out
}

fn expand_provider_vision_candidates(target: &ProviderTarget) -> (Vec<Candidate>, Vec<Candidate>) {
    let mut vision = Vec::new();
    let mut text_only = Vec::new();
    let mut seen_v = HashSet::new();
    let mut seen_t = HashSet::new();

    if let Some(ref vm) = target.vision_model {
        let vm_trimmed = vm.trim();
        if !vm_trimmed.is_empty() {
            let is_vis = target.supports_vision_for_turn(true);
            let cand = Candidate {
                provider: target.provider,
                model: vm_trimmed.to_string(),
                supports_vision: is_vis,
                api_key: target.api_key.clone(),
            };
            if is_vis {
                push_unique(&mut vision, &mut seen_v, cand);
            } else {
                push_unique(&mut text_only, &mut seen_t, cand);
            }
        }
    }

    let primary_cand = Candidate {
        provider: target.provider,
        model: target.model.trim().to_string(),
        supports_vision: target.supports_vision,
        api_key: target.api_key.clone(),
    };
    if target.supports_vision {
        push_unique(&mut vision, &mut seen_v, primary_cand);
    } else {
        push_unique(&mut text_only, &mut seen_t, primary_cand);
    }

    for m in &target.fallback_models {
        let cand = Candidate {
            provider: target.provider,
            model: m.id.trim().to_string(),
            supports_vision: m.supports_vision,
            api_key: target.api_key.clone(),
        };
        if m.supports_vision {
            if vision.len() < MAX_FALLBACK_MODELS_PER_PROVIDER {
                push_unique(&mut vision, &mut seen_v, cand);
            }
        } else if text_only.len() < MAX_FALLBACK_MODELS_PER_PROVIDER {
            push_unique(&mut text_only, &mut seen_t, cand);
        }
    }

    (vision, text_only)
}

/// Sleep in <= 100 ms chunks, returning `false` early if `cancel_check` triggers.
fn sleep_checking_cancel(
    total: Duration,
    cancel_check: Option<&Arc<dyn Fn() -> bool + Send + Sync>>,
) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if cancel_check.is_some_and(|f| f()) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let rem = deadline.duration_since(now);
        std::thread::sleep(rem.min(Duration::from_millis(100)));
    }
}

/// Synchronous `exec_core::engine::Planner` backed by primary + backup provider pool
/// (Gemini, Groq, NVIDIA NIM), multi-model fallback chains, per-target circuit breaker
/// cooldowns, permanent session skip on unavailable models, vision-safe routing, fast text
/// routing, malformed-tool-call recovery, and short cooldown (`<= 10s`) wait-and-retry.
pub struct MultiProviderPlanner {
    connector: Connector,
    primary: ProviderTarget,
    backup: Option<ProviderTarget>,
    extra_backups: Vec<ProviderTarget>,
    primary_timeout: Duration,
    backup_timeout: Duration,
    cooldown: Duration,
    prefer_fastest_text: bool,
    cancel_check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    last_attempts: Option<String>,
    runtime: Runtime,
}

impl MultiProviderPlanner {
    pub fn new(
        connector: Connector,
        primary: ProviderTarget,
        backup: Option<ProviderTarget>,
    ) -> Result<Self, ConnectorError> {
        let primary_timeout = if backup.is_some() || !primary.fallback_models.is_empty() {
            PRIMARY_TIMEOUT_WITH_BACKUP
        } else {
            SINGLE_PROVIDER_TIMEOUT
        };
        Self::with_timeouts(
            connector,
            primary,
            backup,
            primary_timeout,
            SINGLE_PROVIDER_TIMEOUT,
        )
    }

    pub fn with_timeouts(
        connector: Connector,
        primary: ProviderTarget,
        backup: Option<ProviderTarget>,
        primary_timeout: Duration,
        backup_timeout: Duration,
    ) -> Result<Self, ConnectorError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ConnectorError::Network(format!("failed to create async runtime: {e}")))?;
        Ok(Self {
            connector,
            primary,
            backup,
            extra_backups: Vec::new(),
            primary_timeout,
            backup_timeout,
            cooldown: CIRCUIT_BREAKER_COOLDOWN,
            prefer_fastest_text: true,
            cancel_check: None,
            last_attempts: None,
            runtime,
        })
    }

    /// Attach additional backup providers (e.g., NVIDIA NIM alongside Gemini and Groq).
    pub fn with_extra_backups(mut self, backups: Vec<ProviderTarget>) -> Self {
        if !backups.is_empty() {
            self.primary_timeout = self.primary_timeout.min(PRIMARY_TIMEOUT_WITH_BACKUP);
        }
        self.extra_backups = backups;
        self
    }

    /// Override the circuit-breaker cooldown duration (useful for deterministic tests).
    pub fn with_cooldown(mut self, cooldown: Duration) -> Self {
        self.cooldown = cooldown;
        self
    }

    /// Enable or disable routing text-only turns to Groq first when configured.
    /// Defaults to `true`.
    pub fn with_prefer_fastest_text(mut self, prefer: bool) -> Self {
        self.prefer_fastest_text = prefer;
        self
    }

    /// Attach a cancellation callback polled every 100 ms during short cooldown sleeps.
    pub fn with_cancel_check(mut self, cancel_check: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.cancel_check = Some(cancel_check);
        self
    }

    pub fn primary_timeout(&self) -> Duration {
        self.primary_timeout
    }

    pub fn backup_timeout(&self) -> Duration {
        self.backup_timeout
    }

    fn all_targets(&self) -> Vec<&ProviderTarget> {
        let mut list = vec![&self.primary];
        if let Some(ref b) = self.backup {
            list.push(b);
        }
        for extra in &self.extra_backups {
            list.push(extra);
        }
        list
    }

    /// Build the ordered candidate list across all configured providers using live quota
    /// headroom, dense-turn TPM awareness, reliability/speed scoring, cross-provider interleaving,
    /// and strict vision-first separation.
    fn build_candidates(&self, has_image: bool, est_prompt_tokens: usize) -> Vec<Candidate> {
        let mut targets = self.all_targets();
        if !has_image && self.prefer_fastest_text {
            // Text-only turns: move fast Groq to the front while preserving relative order of others.
            targets.sort_by_key(|t| if t.provider == Provider::Groq { 0 } else { 1 });
        } else if has_image {
            // Vision turns: move Gemini multimodal models to the front, then others.
            targets.sort_by_key(|t| if t.provider == Provider::Gemini { 0 } else { 1 });
        }

        let mut out = Vec::new();
        let mut seen = HashSet::new();

        if !has_image {
            let mut all = Vec::new();
            for t in targets {
                for c in expand_provider_text_candidates(t) {
                    push_unique(&mut all, &mut seen, c);
                }
            }
            if !self.prefer_fastest_text {
                return all;
            }
            // Score dynamically (reliability * speed * headroom * dense-turn TPM fit) and
            // interleave across providers so failover always jumps providers first.
            let mut scored: Vec<(f64, usize, Candidate)> = all
                .into_iter()
                .enumerate()
                .map(|(idx, c)| {
                    let s = self.connector.quota.score_candidate(
                        c.provider,
                        &c.model,
                        est_prompt_tokens,
                        false,
                        self.prefer_fastest_text,
                    );
                    (s, idx, c)
                })
                .collect();
            scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let sorted: Vec<Candidate> = scored.into_iter().map(|(_, _, c)| c).collect();
            return interleave_by_provider(sorted, |c| c.provider);
        }

        // Vision turn: ALL verified healthy vision-capable candidates first, then text-only fallbacks.
        let mut vision = Vec::new();
        let mut text_fallbacks = Vec::new();
        for t in targets {
            let (vis, txt) = expand_provider_vision_candidates(t);
            for c in vis {
                push_unique(&mut vision, &mut seen, c);
            }
            for c in txt {
                push_unique(&mut text_fallbacks, &mut seen, c);
            }
        }
        let mut scored_vis: Vec<(f64, usize, Candidate)> = vision
            .into_iter()
            .enumerate()
            .map(|(idx, c)| {
                let s = self.connector.quota.score_candidate(
                    c.provider,
                    &c.model,
                    est_prompt_tokens,
                    true,
                    false,
                );
                (s, idx, c)
            })
            .collect();
        scored_vis.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let sorted_vis: Vec<Candidate> = scored_vis.into_iter().map(|(_, _, c)| c).collect();
        out.extend(interleave_by_provider(sorted_vis, |c| c.provider));
        out.extend(text_fallbacks);
        out
    }
}

impl Planner for MultiProviderPlanner {
    fn outline(&mut self, goal: &str, screen: &Snapshot) -> Vec<String> {
        let candidates = self.build_candidates(false, 600);
        for cand in candidates {
            if self.connector.breaker.is_open(cand.provider, &cand.model) {
                continue;
            }
            let target = ProviderTarget::new(cand.provider, cand.model.clone(), cand.api_key);
            let start = Instant::now();
            match self
                .runtime
                .block_on(self.connector.plan_outline(&target, goal, screen))
            {
                Ok(lines) => {
                    self.connector
                        .breaker
                        .record_success(cand.provider, &cand.model);
                    self.connector.quota.record_success(
                        cand.provider,
                        &cand.model,
                        start.elapsed().as_millis() as u64,
                        false,
                        None,
                    );
                    return lines;
                }
                Err(err) if is_failover_error(&err) => {
                    record_error_on_breaker(
                        &self.connector.breaker,
                        &self.connector.quota,
                        cand.provider,
                        &cand.model,
                        &err,
                        self.cooldown,
                    );
                }
                Err(_) => return Vec::new(),
            }
        }
        Vec::new()
    }

    fn next_action(&mut self, turn: &Turn<'_>) -> Result<Action, String> {
        let has_image = turn.image.is_some();
        let preview = format_user_message(turn, max_user_message_chars(has_image));
        let est_prompt_tokens = estimate_tokens(&preview) + SCHEMA_AND_SYSTEM_OVERHEAD_TOKENS;
        let candidates = self.build_candidates(has_image, est_prompt_tokens);
        let mut log_parts = Vec::with_capacity(candidates.len() + 2);
        let mut last_err: Option<ConnectorError> = None;
        let mut shortest_retry: Option<(Duration, Candidate)> = None;
        let mut malformed_candidate: Option<Candidate> = None;
        let mut all_transient_or_rate = true;
        let mut attempted_any = false;

        // Pre-filter healthy candidates using both CircuitBreaker AND pre-emptive QuotaTracker headroom.
        let mut healthy = Vec::with_capacity(candidates.len());
        let mut shortest_cooling: Option<(Duration, Candidate)> = None;
        for cand in candidates {
            if self
                .connector
                .breaker
                .is_permanently_disabled(cand.provider, &cand.model)
            {
                log_parts.push(format!(
                    "{}/{} skipped(disabled)",
                    cand.provider.as_str(),
                    cand.model
                ));
                continue;
            }
            if let Some(rem) = self.connector.breaker.remaining(cand.provider, &cand.model) {
                log_parts.push(format!(
                    "{}/{} skipped(cd {}s)",
                    cand.provider.as_str(),
                    cand.model,
                    rem.as_secs().max(1)
                ));
                if shortest_cooling
                    .as_ref()
                    .is_none_or(|(best, _)| rem < *best)
                {
                    shortest_cooling = Some((rem, cand));
                }
                continue;
            }
            match self
                .connector
                .quota
                .check_headroom(cand.provider, &cand.model, est_prompt_tokens)
            {
                HeadroomVerdict::Unavailable(reason) => {
                    log_parts.push(format!(
                        "{}/{} skipped({reason})",
                        cand.provider.as_str(),
                        cand.model
                    ));
                }
                HeadroomVerdict::Cooldown(rem) => {
                    log_parts.push(format!(
                        "{}/{} skipped(cd {}s)",
                        cand.provider.as_str(),
                        cand.model,
                        rem.as_secs().max(1)
                    ));
                    if shortest_cooling
                        .as_ref()
                        .is_none_or(|(best, _)| rem < *best)
                    {
                        shortest_cooling = Some((rem, cand));
                    }
                }
                HeadroomVerdict::SkipQuota(wait) => {
                    log_parts.push(format!(
                        "{}/{} skipped(quota {}s)",
                        cand.provider.as_str(),
                        cand.model,
                        wait.as_secs().max(1)
                    ));
                    if shortest_cooling
                        .as_ref()
                        .is_none_or(|(best, _)| wait < *best)
                    {
                        shortest_cooling = Some((wait, cand));
                    }
                }
                HeadroomVerdict::Ok { .. } => healthy.push(cand),
            }
        }

        let total_healthy = healthy.len();
        for (idx, cand) in healthy.into_iter().enumerate() {
            attempted_any = true;
            let has_more_backups = idx + 1 < total_healthy;
            let timeout = if has_image {
                if has_more_backups {
                    self.primary_timeout.min(PRIMARY_TIMEOUT_WITH_BACKUP)
                } else {
                    self.backup_timeout.min(VISION_FINAL_TIMEOUT)
                }
            } else if has_more_backups {
                self.primary_timeout
            } else {
                self.backup_timeout
            };
            let allow_vision = has_image && cand.supports_vision;

            let start = Instant::now();
            let res = self
                .runtime
                .block_on(self.connector.plan_next_action_for_model(
                    cand.provider,
                    &cand.model,
                    &cand.api_key,
                    turn,
                    allow_vision,
                    timeout,
                ));
            let elapsed_ms = start.elapsed().as_millis() as u64;

            match res {
                Ok(action) => {
                    self.connector
                        .breaker
                        .record_success(cand.provider, &cand.model);
                    self.connector.quota.record_success(
                        cand.provider,
                        &cand.model,
                        elapsed_ms,
                        true,
                        Some(cand.supports_vision),
                    );
                    let mode_tag = if has_image && !allow_vision {
                        " ok(text-only)"
                    } else {
                        " ok"
                    };
                    log_parts.push(format!(
                        "{}/{}{mode_tag} {elapsed_ms}ms",
                        cand.provider.as_str(),
                        cand.model
                    ));
                    let summary = log_parts.join(" -> ");
                    eprintln!("[0VR1D3] planner: {summary}");
                    self.last_attempts = Some(summary);
                    return Ok(action);
                }
                Err(err) if is_failover_error(&err) => {
                    log_parts.push(format!(
                        "{}/{} {} {elapsed_ms}ms",
                        cand.provider.as_str(),
                        cand.model,
                        classify_attempt_error(&err)
                    ));
                    record_error_on_breaker(
                        &self.connector.breaker,
                        &self.connector.quota,
                        cand.provider,
                        &cand.model,
                        &err,
                        self.cooldown,
                    );
                    match &err {
                        ConnectorError::RateLimited { .. } if !is_daily_quota_error(&err) => {
                            if let Some(wait) = rate_limit_retry_after(&err) {
                                if shortest_retry.as_ref().is_none_or(|(best, _)| wait < *best) {
                                    shortest_retry = Some((wait, cand));
                                }
                            }
                        }
                        ConnectorError::MalformedToolCall { .. } => {
                            if malformed_candidate.is_none() {
                                malformed_candidate = Some(cand);
                            }
                        }
                        ConnectorError::ModelUnavailable { .. } => {
                            // Disabled permanently; do not count against waiting out short cooldowns.
                        }
                        _ if is_daily_quota_error(&err) => {
                            // Long daily cooldown; do not sleep for it.
                        }
                        _ => {
                            all_transient_or_rate = false;
                        }
                    }
                    last_err = Some(err);
                }
                Err(err) => {
                    log_parts.push(format!(
                        "{}/{} {} {elapsed_ms}ms",
                        cand.provider.as_str(),
                        cand.model,
                        classify_attempt_error(&err)
                    ));
                    let summary = log_parts.join(" -> ");
                    eprintln!("[0VR1D3] planner: {summary}");
                    self.last_attempts = Some(summary);
                    return Err(err.to_string());
                }
            }
        }

        // If every healthy tool-capable target is temporarily on a short cooldown (<= 10s),
        // sleep checking `cancel` every 100 ms and retry the shortest-wait target once.
        let retry_target = if all_transient_or_rate {
            shortest_retry.or(shortest_cooling).or_else(|| {
                if !attempted_any {
                    None
                } else {
                    malformed_candidate.map(|c| (Duration::ZERO, c))
                }
            })
        } else {
            malformed_candidate.map(|c| (Duration::ZERO, c))
        };

        if let Some((wait, cand)) = retry_target {
            if wait <= SHORT_RETRY_MAX {
                if !wait.is_zero() {
                    log_parts.push(format!("retry_wait {}ms", wait.as_millis()));
                    if !sleep_checking_cancel(wait, self.cancel_check.as_ref()) {
                        let summary = log_parts.join(" -> ");
                        eprintln!("[0VR1D3] planner: {summary} -> cancelled");
                        self.last_attempts = Some(summary);
                        return Err("stopped by user".into());
                    }
                } else {
                    log_parts.push("retry_malformed".into());
                }
                let allow_vision = has_image && cand.supports_vision;
                let timeout = if has_image {
                    self.backup_timeout.min(VISION_FINAL_TIMEOUT)
                } else {
                    self.backup_timeout
                };
                let start = Instant::now();
                let res = self
                    .runtime
                    .block_on(self.connector.plan_next_action_for_model(
                        cand.provider,
                        &cand.model,
                        &cand.api_key,
                        turn,
                        allow_vision,
                        timeout,
                    ));
                let elapsed_ms = start.elapsed().as_millis() as u64;
                match res {
                    Ok(action) => {
                        self.connector
                            .breaker
                            .record_success(cand.provider, &cand.model);
                        self.connector.quota.record_success(
                            cand.provider,
                            &cand.model,
                            elapsed_ms,
                            true,
                            Some(cand.supports_vision),
                        );
                        log_parts.push(format!(
                            "{}/{} ok {elapsed_ms}ms",
                            cand.provider.as_str(),
                            cand.model
                        ));
                        let summary = log_parts.join(" -> ");
                        eprintln!("[0VR1D3] planner: {summary}");
                        self.last_attempts = Some(summary);
                        return Ok(action);
                    }
                    Err(err) => {
                        log_parts.push(format!(
                            "{}/{} {} {elapsed_ms}ms",
                            cand.provider.as_str(),
                            cand.model,
                            classify_attempt_error(&err)
                        ));
                        record_error_on_breaker(
                            &self.connector.breaker,
                            &self.connector.quota,
                            cand.provider,
                            &cand.model,
                            &err,
                            self.cooldown,
                        );
                        last_err = Some(err);
                    }
                }
            }
        }

        let summary = log_parts.join(" -> ");
        eprintln!("[0VR1D3] planner: {summary}");
        self.last_attempts = Some(summary);

        match last_err {
            Some(err)
                if total_healthy <= 1 && self.backup.is_none() && self.extra_backups.is_empty() =>
            {
                Err(format!("{err} (no backup provider configured)"))
            }
            Some(err) => Err(err.to_string()),
            None => Err("all configured models are temporarily in cooldown or unavailable".into()),
        }
    }

    fn last_attempt_summary(&self) -> Option<String> {
        self.last_attempts.clone()
    }
}

//! High-level connector client and `exec_core::engine::Planner` implementation.

use crate::prompt::{
    format_outline_message, format_user_message, max_user_message_chars, parse_action,
    parse_outline_lines, OUTLINE_PROMPT, SYSTEM_PROMPT, TOOL_RETRY_REMINDER,
};
use crate::providers::{GeminiBackend, OpenAiCompatBackend, ProviderBackend, ToolRequest};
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
/// Default cooldown applied to a `(provider, model)` target after Timeout / 5xx / 429.
pub const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(90);
/// Upper cap on provider-supplied `Retry-After` cooldown durations.
pub const MAX_CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(300);
/// Maximum short `Retry-After` duration to sleep and retry once when all candidates are rate-limited.
pub const SHORT_RETRY_MAX: Duration = Duration::from_secs(5);
/// Maximum number of fallback models tried per provider chain.
pub const MAX_FALLBACK_MODELS_PER_PROVIDER: usize = 4;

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
}

impl CircuitBreaker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Put `(provider, model)` into cooldown for `duration`.
    pub fn trip(&self, provider: Provider, model: &str, duration: Duration) {
        let clamped = duration.min(MAX_CIRCUIT_BREAKER_COOLDOWN);
        if clamped.is_zero() {
            return;
        }
        if let Ok(mut map) = self.cooldowns.lock() {
            map.insert((provider, model.to_string()), Instant::now() + clamped);
        }
    }

    /// Clear any active cooldown for `(provider, model)` after a successful response.
    pub fn record_success(&self, provider: Provider, model: &str) {
        if let Ok(mut map) = self.cooldowns.lock() {
            map.remove(&(provider, model.to_string()));
        }
    }

    /// Remaining cooldown duration if `(provider, model)` is currently tripped.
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

    /// Returns `true` when `(provider, model)` is currently in cooldown.
    pub fn is_open(&self, provider: Provider, model: &str) -> bool {
        self.remaining(provider, model).is_some()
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
/// Cheaply `Clone`-able: shares the underlying `reqwest::Client` pool and circuit breaker.
#[derive(Clone)]
pub struct Connector {
    client: Client,
    gemini: GeminiBackend,
    groq: OpenAiCompatBackend,
    breaker: CircuitBreaker,
}

impl Connector {
    /// Construct a connector targeting the official Gemini and Groq HTTPS endpoints.
    pub fn new() -> Result<Self, ConnectorError> {
        Self::with_base_urls(&HashMap::new())
    }

    /// Construct a connector with optional per-provider base URL overrides.
    ///
    /// Intended for offline `#[cfg(test)]` loopback server tests.
    pub fn with_base_urls(overrides: &HashMap<Provider, String>) -> Result<Self, ConnectorError> {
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

        Ok(Self {
            client,
            gemini: GeminiBackend::new(gemini_url),
            groq: OpenAiCompatBackend::new(Provider::Groq, groq_url),
            breaker: CircuitBreaker::new(),
        })
    }

    /// Shared per-`(provider, model)` circuit breaker.
    pub fn circuit_breaker(&self) -> &CircuitBreaker {
        &self.breaker
    }

    fn backend(&self, provider: Provider) -> &dyn ProviderBackend {
        match provider {
            Provider::Gemini => &self.gemini,
            Provider::Groq => &self.groq,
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
        self.backend(provider)
            .chat_once(&self.client, model.trim(), api_key, None, prompt)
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
                },
            )
            .await?;

        if let Some(call) = first.tool_calls.into_iter().next() {
            return parse_action(&call.name, call.args);
        }

        // No tool call came back: retry once with a reminder.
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
                    reminder: Some(TOOL_RETRY_REMINDER),
                    timeout,
                },
            )
            .await?;

        if let Some(call) = retry.tool_calls.into_iter().next() {
            return parse_action(&call.name, call.args);
        }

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
            | ConnectorError::Network(_)
    )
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

/// Synchronous `exec_core::engine::Planner` backed by primary + optional backup provider,
/// multi-model fallback chains, per-target circuit breaker cooldowns, vision-safe routing,
/// fast text routing, and short `Retry-After` (`<= 5s`) single retry.
pub struct MultiProviderPlanner {
    connector: Connector,
    primary: ProviderTarget,
    backup: Option<ProviderTarget>,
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
            primary_timeout,
            backup_timeout,
            cooldown: CIRCUIT_BREAKER_COOLDOWN,
            prefer_fastest_text: true,
            cancel_check: None,
            last_attempts: None,
            runtime,
        })
    }

    /// Override the circuit-breaker cooldown duration (useful for deterministic tests).
    pub fn with_cooldown(mut self, cooldown: Duration) -> Self {
        self.cooldown = cooldown;
        self
    }

    /// Enable or disable routing text-only turns to Groq first when both Groq & Gemini are configured.
    /// Defaults to `true`.
    pub fn with_prefer_fastest_text(mut self, prefer: bool) -> Self {
        self.prefer_fastest_text = prefer;
        self
    }

    /// Attach a cancellation callback polled every 100 ms during short `Retry-After` sleeps.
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

    fn has_groq_and_gemini(&self) -> bool {
        let Some(ref b) = self.backup else {
            return false;
        };
        matches!(
            (self.primary.provider, b.provider),
            (Provider::Gemini, Provider::Groq) | (Provider::Groq, Provider::Gemini)
        )
    }

    /// Build the ordered candidate list for this turn (separate text vs. vision routing).
    fn build_candidates(&self, has_image: bool) -> Vec<Candidate> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        let (first, second) = match self.backup {
            Some(ref b) => {
                if !has_image && self.prefer_fastest_text && self.has_groq_and_gemini() {
                    // Text-only turn: prefer fast Groq (~500 ms) ahead of Gemini.
                    if self.primary.provider == Provider::Groq {
                        (&self.primary, Some(b))
                    } else {
                        (b, Some(&self.primary))
                    }
                } else if has_image && self.has_groq_and_gemini() {
                    // Vision turn: prefer Gemini multimodal models ahead of Groq.
                    if self.primary.provider == Provider::Gemini {
                        (&self.primary, Some(b))
                    } else {
                        (b, Some(&self.primary))
                    }
                } else {
                    (&self.primary, Some(b))
                }
            }
            None => (&self.primary, None),
        };

        if !has_image {
            for c in expand_provider_text_candidates(first) {
                push_unique(&mut out, &mut seen, c);
            }
            if let Some(s) = second {
                for c in expand_provider_text_candidates(s) {
                    push_unique(&mut out, &mut seen, c);
                }
            }
            return out;
        }

        // Vision turn: ALL vision-capable candidates first, then text-only fallbacks.
        let (v1, t1) = expand_provider_vision_candidates(first);
        let (v2, t2) = match second {
            Some(s) => expand_provider_vision_candidates(s),
            None => (Vec::new(), Vec::new()),
        };
        for c in v1.into_iter().chain(v2) {
            push_unique(&mut out, &mut seen, c);
        }
        for c in t1.into_iter().chain(t2) {
            push_unique(&mut out, &mut seen, c);
        }
        out
    }
}

impl Planner for MultiProviderPlanner {
    fn outline(&mut self, goal: &str, screen: &Snapshot) -> Vec<String> {
        let candidates = self.build_candidates(false);
        for cand in candidates {
            if self.connector.breaker.is_open(cand.provider, &cand.model) {
                continue;
            }
            let target = ProviderTarget::new(cand.provider, cand.model.clone(), cand.api_key);
            match self
                .runtime
                .block_on(self.connector.plan_outline(&target, goal, screen))
            {
                Ok(lines) => {
                    self.connector
                        .breaker
                        .record_success(cand.provider, &cand.model);
                    return lines;
                }
                Err(err) if is_failover_error(&err) => {
                    if let Some(cd) = cooldown_for_error(&err, self.cooldown) {
                        self.connector.breaker.trip(cand.provider, &cand.model, cd);
                    }
                }
                Err(_) => return Vec::new(),
            }
        }
        Vec::new()
    }

    fn next_action(&mut self, turn: &Turn<'_>) -> Result<Action, String> {
        let has_image = turn.image.is_some();
        let candidates = self.build_candidates(has_image);
        let mut log_parts = Vec::with_capacity(candidates.len() + 1);
        let mut last_err: Option<ConnectorError> = None;
        let mut shortest_retry: Option<(Duration, Candidate)> = None;
        let mut all_rate_limited = true;
        let mut attempted_any = false;

        // Pre-filter healthy candidates; record skipped cooling-down entries with 0 ms overhead.
        let mut healthy = Vec::with_capacity(candidates.len());
        let mut shortest_cooling: Option<(Duration, Candidate)> = None;
        for cand in candidates {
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
            } else {
                healthy.push(cand);
            }
        }

        let total_healthy = healthy.len();
        for (idx, cand) in healthy.into_iter().enumerate() {
            attempted_any = true;
            let has_more_backups = idx + 1 < total_healthy;
            let timeout = if has_more_backups {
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
                    if let Some(cd) = cooldown_for_error(&err, self.cooldown) {
                        self.connector.breaker.trip(cand.provider, &cand.model, cd);
                    }
                    if matches!(err, ConnectorError::RateLimited { .. }) {
                        if let Some(wait) = rate_limit_retry_after(&err) {
                            if shortest_retry.as_ref().is_none_or(|(best, _)| wait < *best) {
                                shortest_retry = Some((wait, cand));
                            }
                        }
                    } else {
                        all_rate_limited = false;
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

        // If all candidates are temporarily rate-limited with a short Retry-After <= 5s,
        // sleep (checking cancel every 100 ms) and retry the shortest-wait candidate once.
        let retry_target = if all_rate_limited {
            shortest_retry.or_else(|| {
                if !attempted_any {
                    shortest_cooling
                } else {
                    None
                }
            })
        } else {
            None
        };

        if let Some((wait, cand)) = retry_target {
            if wait <= SHORT_RETRY_MAX {
                log_parts.push(format!("retry_wait {}ms", wait.as_millis()));
                if !sleep_checking_cancel(wait, self.cancel_check.as_ref()) {
                    let summary = log_parts.join(" -> ");
                    eprintln!("[0VR1D3] planner: {summary} -> cancelled");
                    self.last_attempts = Some(summary);
                    return Err("stopped by user".into());
                }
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
                        self.backup_timeout,
                    ));
                let elapsed_ms = start.elapsed().as_millis() as u64;
                match res {
                    Ok(action) => {
                        self.connector
                            .breaker
                            .record_success(cand.provider, &cand.model);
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
                        if let Some(cd) = cooldown_for_error(&err, self.cooldown) {
                            self.connector.breaker.trip(cand.provider, &cand.model, cd);
                        }
                        last_err = Some(err);
                    }
                }
            }
        }

        let summary = log_parts.join(" -> ");
        eprintln!("[0VR1D3] planner: {summary}");
        self.last_attempts = Some(summary);

        match last_err {
            Some(err) if total_healthy <= 1 && self.backup.is_none() => {
                Err(format!("{err} (no backup provider configured)"))
            }
            Some(err) => Err(err.to_string()),
            None => Err("all configured models are temporarily in cooldown".into()),
        }
    }

    fn last_attempt_summary(&self) -> Option<String> {
        self.last_attempts.clone()
    }
}

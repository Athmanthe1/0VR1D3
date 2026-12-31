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
use std::collections::HashMap;
use std::sync::Once;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

/// Fast-fail per-attempt timeout when a backup provider is configured.
pub const PRIMARY_TIMEOUT_WITH_BACKUP: Duration = Duration::from_secs(15);
/// Per-attempt timeout when only a single provider is configured (or on the final backup call).
pub const SINGLE_PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);

static RUSTLS_INIT: Once = Once::new();

fn ensure_rustls_provider() {
    RUSTLS_INIT.call_once(|| {
        // Using `ring` avoids requiring `cmake`/`nasm` (needed by `aws-lc-rs`)
        // across Linux dev and Windows MSVC builds.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// HTTP model connector using `reqwest` + `rustls` (ring) with zero hard-coded model IDs.
/// Cheaply `Clone`-able: shares the underlying `reqwest::Client` connection pool.
#[derive(Clone)]
pub struct Connector {
    client: Client,
    gemini: GeminiBackend,
    groq: OpenAiCompatBackend,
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
        })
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
    ///
    /// - If zero tool calls return, retries once with a reminder, then errors.
    /// - If multiple tool calls return, takes the first one.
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
        let max_chars = max_user_message_chars(has_image);
        let user_text = format_user_message(turn, max_chars);
        let backend = self.backend(target.provider);

        let first = backend
            .request_tool_call(
                &self.client,
                model,
                &target.api_key,
                ToolRequest {
                    system: SYSTEM_PROMPT,
                    user_text: &user_text,
                    mode: turn.mode,
                    image_png: turn.image,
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
                &target.api_key,
                ToolRequest {
                    system: SYSTEM_PROMPT,
                    user_text: &user_text,
                    mode: turn.mode,
                    image_png: turn.image,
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

fn classify_attempt_error(err: &ConnectorError) -> &'static str {
    match err {
        ConnectorError::RateLimited { .. } => "429",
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

/// Synchronous `exec_core::engine::Planner` backed by primary + optional fallback provider.
///
/// Uses a fast-fail 15s primary timeout when a backup provider is configured (30s when
/// single-provider), falling back immediately on `RateLimited` or `Network` (including
/// timeout) without repeating any executed action.
pub struct MultiProviderPlanner {
    connector: Connector,
    primary: ProviderTarget,
    backup: Option<ProviderTarget>,
    primary_timeout: Duration,
    backup_timeout: Duration,
    last_attempts: Option<String>,
    runtime: Runtime,
}

impl MultiProviderPlanner {
    pub fn new(
        connector: Connector,
        primary: ProviderTarget,
        backup: Option<ProviderTarget>,
    ) -> Result<Self, ConnectorError> {
        let primary_timeout = if backup.is_some() {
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
            last_attempts: None,
            runtime,
        })
    }

    pub fn primary_timeout(&self) -> Duration {
        self.primary_timeout
    }

    pub fn backup_timeout(&self) -> Duration {
        self.backup_timeout
    }
}

impl Planner for MultiProviderPlanner {
    fn outline(&mut self, goal: &str, screen: &Snapshot) -> Vec<String> {
        let res = self
            .runtime
            .block_on(self.connector.plan_outline(&self.primary, goal, screen));
        match res {
            Ok(lines) => lines,
            Err(
                ConnectorError::RateLimited { .. }
                | ConnectorError::ModelUnavailable { .. }
                | ConnectorError::Network(_),
            ) => {
                if let Some(ref backup) = self.backup {
                    self.runtime
                        .block_on(self.connector.plan_outline(backup, goal, screen))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            }
            Err(_) => Vec::new(),
        }
    }

    fn next_action(&mut self, turn: &Turn<'_>) -> Result<Action, String> {
        let mut log_parts = Vec::with_capacity(2);
        let has_image = turn.image.is_some();
        let primary_model = self.primary.model_for_turn(has_image);
        let p_start = Instant::now();
        let primary_res = self
            .runtime
            .block_on(self.connector.plan_next_action_with_timeout(
                &self.primary,
                turn,
                self.primary_timeout,
            ));
        let p_ms = p_start.elapsed().as_millis() as u64;

        match primary_res {
            Ok(action) => {
                log_parts.push(format!(
                    "{}/{} ok {}ms",
                    self.primary.provider.as_str(),
                    primary_model,
                    p_ms
                ));
                let summary = log_parts.join(" -> ");
                eprintln!("[0VR1D3] planner: {summary}");
                self.last_attempts = Some(summary);
                Ok(action)
            }
            Err(
                ref err @ (ConnectorError::RateLimited { .. }
                | ConnectorError::ModelUnavailable { .. }
                | ConnectorError::Network(_)),
            ) => {
                log_parts.push(format!(
                    "{}/{} {} {}ms",
                    self.primary.provider.as_str(),
                    primary_model,
                    classify_attempt_error(err),
                    p_ms
                ));
                if let Some(ref backup) = self.backup {
                    let backup_model = backup.model_for_turn(has_image);
                    let b_start = Instant::now();
                    let backup_res =
                        self.runtime
                            .block_on(self.connector.plan_next_action_with_timeout(
                                backup,
                                turn,
                                self.backup_timeout,
                            ));
                    let b_ms = b_start.elapsed().as_millis() as u64;
                    match backup_res {
                        Ok(action) => {
                            log_parts.push(format!(
                                "{}/{} ok {}ms",
                                backup.provider.as_str(),
                                backup_model,
                                b_ms
                            ));
                            let summary = log_parts.join(" -> ");
                            eprintln!("[0VR1D3] planner: {summary}");
                            self.last_attempts = Some(summary);
                            Ok(action)
                        }
                        Err(b_err) => {
                            log_parts.push(format!(
                                "{}/{} {} {}ms",
                                backup.provider.as_str(),
                                backup_model,
                                classify_attempt_error(&b_err),
                                b_ms
                            ));
                            let summary = log_parts.join(" -> ");
                            eprintln!("[0VR1D3] planner: {summary}");
                            self.last_attempts = Some(summary);
                            Err(b_err.to_string())
                        }
                    }
                } else {
                    let summary = log_parts.join(" -> ");
                    eprintln!("[0VR1D3] planner: {summary}");
                    self.last_attempts = Some(summary);
                    Err(format!("{err} (no backup provider configured)"))
                }
            }
            Err(err) => {
                log_parts.push(format!(
                    "{}/{} {} {}ms",
                    self.primary.provider.as_str(),
                    primary_model,
                    classify_attempt_error(&err),
                    p_ms
                ));
                let summary = log_parts.join(" -> ");
                eprintln!("[0VR1D3] planner: {summary}");
                self.last_attempts = Some(summary);
                Err(err.to_string())
            }
        }
    }

    fn last_attempt_summary(&self) -> Option<String> {
        self.last_attempts.clone()
    }
}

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
use std::time::Duration;
use tokio::runtime::Runtime;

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
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(90))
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

    /// Request exactly one validated `Action` for the given turn.
    ///
    /// - If zero tool calls return, retries once with a reminder, then errors.
    /// - If multiple tool calls return, takes the first one.
    pub async fn plan_next_action(
        &self,
        target: &ProviderTarget,
        turn: &Turn<'_>,
    ) -> Result<Action, ConnectorError> {
        let max_chars = max_user_message_chars(turn.image.is_some());
        let user_text = format_user_message(turn, max_chars);
        let backend = self.backend(target.provider);

        let first = backend
            .request_tool_call(
                &self.client,
                &target.model,
                &target.api_key,
                ToolRequest {
                    system: SYSTEM_PROMPT,
                    user_text: &user_text,
                    image_png: turn.image,
                    reminder: None,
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
                &target.model,
                &target.api_key,
                ToolRequest {
                    system: SYSTEM_PROMPT,
                    user_text: &user_text,
                    image_png: turn.image,
                    reminder: Some(TOOL_RETRY_REMINDER),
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

/// Synchronous `exec_core::engine::Planner` backed by primary + optional fallback provider.
///
/// Automatically falls back from `primary` to `backup` on `RateLimited` or `Network`
/// (timeout / transient outage), without repeating any executed action (planning is
/// side-effect-free).
pub struct MultiProviderPlanner {
    connector: Connector,
    primary: ProviderTarget,
    backup: Option<ProviderTarget>,
    runtime: Runtime,
}

impl MultiProviderPlanner {
    pub fn new(
        connector: Connector,
        primary: ProviderTarget,
        backup: Option<ProviderTarget>,
    ) -> Result<Self, ConnectorError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ConnectorError::Network(format!("failed to create async runtime: {e}")))?;
        Ok(Self {
            connector,
            primary,
            backup,
            runtime,
        })
    }
}

impl Planner for MultiProviderPlanner {
    fn outline(&mut self, goal: &str, screen: &Snapshot) -> Vec<String> {
        let res = self
            .runtime
            .block_on(self.connector.plan_outline(&self.primary, goal, screen));
        match res {
            Ok(lines) => lines,
            Err(ConnectorError::RateLimited { .. } | ConnectorError::Network(_)) => {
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
        match self
            .runtime
            .block_on(self.connector.plan_next_action(&self.primary, turn))
        {
            Ok(action) => Ok(action),
            Err(err @ (ConnectorError::RateLimited { .. } | ConnectorError::Network(_))) => {
                if let Some(ref backup) = self.backup {
                    self.runtime
                        .block_on(self.connector.plan_next_action(backup, turn))
                        .map_err(|e| e.to_string())
                } else {
                    Err(format!("{err} (no backup provider configured)"))
                }
            }
            Err(err) => Err(err.to_string()),
        }
    }
}

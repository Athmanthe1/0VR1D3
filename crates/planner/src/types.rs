//! Core types for provider discovery, authentication, and errors.

use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

/// Supported LLM providers.
///
/// OpenRouter plugs into `OpenAiCompatBackend` in Step 10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Gemini,
    Groq,
    #[serde(rename = "nvidia_nim")]
    NvidiaNim,
}

impl Provider {
    /// Stable lowercase identifier used for Credential Manager targets and IPC.
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Gemini => "gemini",
            Provider::Groq => "groq",
            Provider::NvidiaNim => "nvidia_nim",
        }
    }

    /// Human-readable display label.
    pub fn display_name(self) -> &'static str {
        match self {
            Provider::Gemini => "Gemini",
            Provider::Groq => "Groq",
            Provider::NvidiaNim => "NVIDIA NIM",
        }
    }

    /// Default HTTPS API base URL (no trailing slash).
    pub fn default_base_url(self) -> &'static str {
        match self {
            Provider::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Provider::Groq => "https://api.groq.com/openai/v1",
            Provider::NvidiaNim => "https://integrate.api.nvidia.com/v1",
        }
    }

    /// All currently enabled providers.
    pub const ALL: &'static [Provider] = &[Provider::Gemini, Provider::Groq, Provider::NvidiaNim];
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Zeroizing API key wrapper that never prints its raw value in `Debug` output.
#[derive(Clone)]
pub struct ApiKey(Zeroizing<String>);

impl ApiKey {
    /// Wrap a raw API key string after trimming surrounding whitespace.
    pub fn new(raw: impl Into<String>) -> Self {
        let mut s: String = raw.into();
        let trimmed = s.trim().to_string();
        s.zeroize();
        Self(Zeroizing::new(trimmed))
    }

    /// Returns the raw key strictly for outbound HTTP authentication headers.
    pub(crate) fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// Returns `true` when the wrapped key is empty.
    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey([REDACTED])")
    }
}

impl From<String> for ApiKey {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for ApiKey {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

/// Live model metadata returned by a provider's `/models` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub supports_vision: bool,
    pub context_window: Option<u64>,
}

/// Concrete provider, live-selected model ID, optional vision model ID, fallback chain,
/// and API key for planner calls.
#[derive(Debug, Clone)]
pub struct ProviderTarget {
    pub provider: Provider,
    pub model: String,
    pub supports_vision: bool,
    pub vision_model: Option<String>,
    pub fallback_models: Vec<ModelInfo>,
    pub api_key: ApiKey,
}

impl ProviderTarget {
    pub fn new(provider: Provider, model: impl Into<String>, api_key: ApiKey) -> Self {
        let model = model.into();
        let supports_vision = crate::providers::infer_supports_vision(provider, &model);
        Self {
            provider,
            model,
            supports_vision,
            vision_model: None,
            fallback_models: Vec::new(),
            api_key,
        }
    }

    /// Explicitly set whether the primary `model` supports multimodal image inputs.
    pub fn with_supports_vision(mut self, supports_vision: bool) -> Self {
        self.supports_vision = supports_vision;
        self
    }

    /// Attach an optional vision model used automatically on turns with a screenshot image.
    pub fn with_vision_model(mut self, vision_model: Option<String>) -> Self {
        self.vision_model = vision_model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        self
    }

    /// Attach live-discovered fallback models for this provider (zero hard-coded IDs).
    pub fn with_fallback_models(mut self, models: Vec<ModelInfo>) -> Self {
        self.fallback_models = models;
        self
    }

    /// Select the model ID to use for this turn, routing screenshot turns to `vision_model`
    /// when configured and falling back to `model` otherwise.
    pub fn model_for_turn(&self, has_image: bool) -> &str {
        if has_image {
            if let Some(ref vm) = self.vision_model {
                if !vm.trim().is_empty() {
                    return vm.trim();
                }
            }
        }
        self.model.trim()
    }

    /// Return whether the model selected for `has_image` supports image payloads.
    pub fn supports_vision_for_turn(&self, has_image: bool) -> bool {
        if has_image {
            if let Some(ref vm) = self.vision_model {
                let trimmed = vm.trim();
                if !trimmed.is_empty() {
                    if let Some(info) = self.fallback_models.iter().find(|m| m.id == trimmed) {
                        return info.supports_vision;
                    }
                    return crate::providers::infer_supports_vision(self.provider, trimmed);
                }
            }
        }
        self.supports_vision
    }
}

/// Normalized tool call extracted from a provider response.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub args: serde_json::Value,
}

/// Structured errors returned by the model connector.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConnectorError {
    #[error("Invalid API key: {0}")]
    InvalidKey(String),

    #[error("{provider} rate limit reached: {message}")]
    RateLimited {
        provider: Provider,
        retry_after_secs: Option<u64>,
        retry_after_ms: Option<u64>,
        message: String,
    },

    #[error("{provider} service unavailable (HTTP {status}): {message}")]
    ServiceUnavailable {
        provider: Provider,
        status: u16,
        message: String,
    },

    #[error("Network error: {0}")]
    Network(String),

    #[error("{provider} model unavailable: {message}")]
    ModelUnavailable { provider: Provider, message: String },

    #[error("{provider} malformed tool call: {message}")]
    MalformedToolCall { provider: Provider, message: String },

    #[error("Unexpected provider response: {0}")]
    BadResponse(String),

    #[error("Model did not return a tool call: {0}")]
    NoToolCall(String),

    #[error("Unknown tool returned by model: {0}")]
    UnknownTool(String),

    #[error("Invalid tool arguments: {0}")]
    InvalidArgs(String),
}

/// Replace any accidental occurrence of the raw API key in an error string.
pub(crate) fn scrub_secret(text: &str, api_key: &ApiKey) -> String {
    let secret = api_key.expose();
    if secret.len() >= 4 && text.contains(secret) {
        text.replace(secret, "[REDACTED]")
    } else {
        text.to_string()
    }
}

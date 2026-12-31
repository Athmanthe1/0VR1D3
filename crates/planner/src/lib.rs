//! Live model discovery and single-tool-call planner connector for 0VR1D3.

pub mod connector;
pub mod prompt;
pub mod providers;
pub mod quota;
pub mod types;

#[cfg(test)]
mod tests;

pub use connector::{
    CircuitBreaker, Connector, MultiProviderPlanner, CIRCUIT_BREAKER_COOLDOWN,
    PRIMARY_TIMEOUT_WITH_BACKUP, SHORT_RETRY_MAX, SINGLE_PROVIDER_TIMEOUT, VISION_FINAL_TIMEOUT,
};
pub use providers::SCREENSHOT_OMITTED_NOTE;
pub use quota::{
    default_model_stats_path, interleave_by_provider, parse_reset_duration, suggest_best_models,
    targets_from_suggestion, HeadroomVerdict, ModelHealth, ModelSuggestion,
    ProviderSuggestionSummary, QuotaTracker, RateLimitHeaders, RecommendedModel,
    DENSE_PROMPT_TOKENS, TOKEN_HEADROOM_RESERVE,
};
pub use types::{ApiKey, ConnectorError, ModelInfo, Provider, ProviderTarget};

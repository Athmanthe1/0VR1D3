//! Live model discovery and single-tool-call planner connector for 0VR1D3.

pub mod connector;
pub mod prompt;
pub mod providers;
pub mod types;

#[cfg(test)]
mod tests;

pub use connector::{
    CircuitBreaker, Connector, MultiProviderPlanner, CIRCUIT_BREAKER_COOLDOWN,
    PRIMARY_TIMEOUT_WITH_BACKUP, SHORT_RETRY_MAX, SINGLE_PROVIDER_TIMEOUT,
};
pub use providers::SCREENSHOT_OMITTED_NOTE;
pub use types::{ApiKey, ConnectorError, ModelInfo, Provider, ProviderTarget};

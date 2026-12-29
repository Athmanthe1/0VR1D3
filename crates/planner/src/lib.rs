//! Live model discovery and single-tool-call planner connector for 0VR1D3.

pub mod connector;
pub mod prompt;
pub mod providers;
pub mod types;

#[cfg(test)]
mod tests;

pub use connector::{Connector, MultiProviderPlanner};
pub use types::{ApiKey, ConnectorError, ModelInfo, Provider, ProviderTarget};

//! Windows automation backend and OS secret storage for 0VR1D3.
//!
//! All Win32 / UI Automation / SendInput implementations are gated behind
//! `#[cfg(windows)]` so Linux checks and tests remain clean.

pub mod secret_store;

#[cfg(windows)]
pub mod win32 {}

pub use secret_store::{default_store, target_name, MemorySecretStore, SecretStore};

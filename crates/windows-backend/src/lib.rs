//! Windows automation backend for 0VR1D3.
//!
//! All Win32 / UI Automation / SendInput implementations are gated behind
//! `#[cfg(windows)]` so Linux checks and tests remain clean.

#[cfg(windows)]
pub mod win32 {}

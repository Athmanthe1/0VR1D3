//! Windows automation backend and OS secret storage for 0VR1D3.
//!
//! All Win32 / UI Automation implementations are gated behind `#[cfg(windows)]`
//! so Linux checks and tests remain clean. Step 4 (M1–M2) provides read-only
//! observation (`observe()`), `list_windows`, `focus_window`, `wait_for`, and
//! the native Win32 click-through `GuideOverlay` (`point_at`).

pub mod backend;
pub mod model;
pub mod safety_state;
pub mod secret_store;

#[cfg(windows)]
pub mod guide_overlay;
#[cfg(windows)]
pub mod hooks;
#[cfg(windows)]
pub mod uia_worker;

pub use backend::{
    enable_per_monitor_dpi_aware, get_window_rect, list_desktop_windows,
    set_window_exclude_from_capture, start_input_hooks, InputHookHandle, WindowsBackend,
};
pub use model::{
    compute_overlay_layout, finalize_snapshot, format_overlay_label, format_window_list,
    sanitize_element, scale_for_dpi, snapshot_contains_text, snapshot_fingerprint, truncate_chars,
    OverlayLayout, VirtualDesktop, WindowInfo, MAX_ELEMENTS, MAX_NAME_CHARS, MAX_VALUE_CHARS,
};
pub use safety_state::{
    global_safety, is_physical_keyboard_event, is_physical_mouse_event, monotonic_ms,
    rect_contains, MouseEventKind, PhysicalClickVerdict, SafetyState, APPROVAL_TIMEOUT_SECS,
    DOUBLE_ESC_WINDOW_MS, OVR1D3_EXTRA_INFO, PHYSICAL_CLICK_WINDOW_MS, VK_ESCAPE_CODE,
};
pub use secret_store::{default_store, target_name, MemorySecretStore, SecretStore};

//! Windows automation backend and OS secret storage for 0VR1D3.
//!
//! All Win32 / WinRT / UI Automation implementations are gated behind `#[cfg(windows)]`
//! so Linux checks, lints, and unit tests remain green.
//! Step 6 (M4–M6) adds Background UIA actions (`click`, `set_text`, `scroll`, `open_app`,
//! `open_url`), Drive `SendInput` with `OVR1D3_EXTRA_INFO` tagging and RAII key release,
//! and single-window Windows Graphics Capture (`screenshot` + `click_point`).

pub mod backend;
pub mod input_math;
pub mod model;
pub mod safety_state;
pub mod secret_store;

#[cfg(windows)]
pub mod guide_overlay;
#[cfg(windows)]
pub mod hooks;
#[cfg(windows)]
pub mod input_drive;
#[cfg(windows)]
pub mod shell_apps;
#[cfg(windows)]
pub mod uia_worker;
#[cfg(windows)]
pub mod wgc_capture;

pub use backend::{
    capture_foreground_external_hwnd, describe_window_hwnd, enable_per_monitor_dpi_aware,
    flush_stdin_buffer, focus_window_hwnd, force_foreground, get_window_rect, list_desktop_windows,
    set_window_exclude_from_capture, start_input_hooks, wait_release_for_handoff,
    wait_until_start_keys_released, InputHookHandle, WindowsBackend,
};
pub use input_math::{
    classify_char_input, compute_scaled_dimensions, downscale_bgra_to_rgba, encode_rgba_png,
    interpolate_mouse_path, is_safe_app_query, is_safe_aumid, is_safe_http_url,
    is_win32_edit_class, match_start_menu_app, parse_key_chord, split_typing_chunks, CaptureMeta,
    CharInputPlan, HeldInputTracker, KeySpec, MouseButton, ParsedChord, StartMenuApp,
    StartMenuTarget, TextSegment, CHAR_PACING_MS, EDIT_CLEAR_SETTLE_MS, MAX_SCREENSHOT_WIDTH,
    MOUSE_MOVE_DURATION_MS, MOUSE_MOVE_STEPS, SETTLE_MAX_MS, SETTLE_POLL_MS, SETTLE_STABLE_MS,
    TYPING_CHUNK_CHARS, UNICODE_CHAR_PACING_MS, VK_CHAR_PACING_MS,
};
pub use model::{
    classify_drive_typing_outcome, clip_element_to_viewport, compute_overlay_layout,
    element_priority_tier, evaluate_hit_test, filter_external_hwnd, filter_external_window,
    finalize_snapshot, format_overlay_label, format_window_list, intersect_rects, is_browser_app,
    is_own_window_process, is_placeholder_browser_title, is_repetitive_row_role,
    is_url_handoff_ready, rect_center_in, sanitize_element, scale_for_dpi,
    select_prioritized_elements, should_prefer_drive_typing_for_set_text,
    should_query_text_pattern, snapshot_contains_text, snapshot_fingerprint,
    target_closed_snapshot, truncate_chars, url_host_hint, value_readback_matches,
    window_matches_app_query, ObservedCandidate, OverlayLayout, VirtualDesktop, WindowInfo,
    MAX_ELEMENTS, MAX_NAME_CHARS, MAX_REPETITIVE_ROWS, MAX_VALUE_CHARS, MAX_WALK_NODES,
};
pub use safety_state::{
    global_safety, is_physical_keyboard_event, is_physical_mouse_event, monotonic_ms,
    rect_contains, MouseEventKind, PhysicalClickVerdict, SafetyState, APPROVAL_TIMEOUT_SECS,
    DOUBLE_ESC_WINDOW_MS, HANDOFF_MOUSE_GRACE_MS, MOUSE_MOVE_GRACE_MS,
    MOUSE_MOVE_PAUSE_THRESHOLD_PX, MOUSE_MOVE_WINDOW_MS, MOUSE_PAUSE_DEADZONE_PX,
    OVR1D3_EXTRA_INFO, PHYSICAL_CLICK_WINDOW_MS, POST_LAUNCH_MOUSE_GRACE_MS, VK_ESCAPE_CODE,
    VK_PACKET_CODE,
};
pub use secret_store::{default_store, target_name, MemorySecretStore, SecretStore};

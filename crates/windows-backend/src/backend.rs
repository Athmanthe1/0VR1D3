//! Cross-platform `WindowsBackend` implementing `exec_core::engine::Backend`.
//!
//! Step 6 (M4–M6):
//! - **M4 (`Background`):** UIA patterns (`Invoke`, `Toggle`, `SelectionItem`, `ExpandCollapse`,
//!   `ValuePattern`, `ScrollPattern`) without moving the mouse or stealing focus, plus safe
//!   Start Menu `open_app`, `http://`/`https://` `open_url`, and `wait_for`.
//! - **M5 (`Drive`):** `SendInput` tagged with `OVR1D3_EXTRA_INFO`, smooth virtual-desktop
//!   mouse travel (~150 ms), foreground + UIA hit-test guards, modifier-release wait, 20-char
//!   chunked Unicode typing (`\n` -> `Shift+Enter`), `press_keys`, and RAII `Drop` release.
//! - **M6 (`WGC`):** Single-window Windows Graphics Capture (`screenshot` <= 1280 px PNG)
//!   and exact `click_point` inverse mapping back into physical screen pixels.

use crate::input_math::CaptureMeta;
#[cfg(windows)]
use crate::input_math::{SETTLE_MAX_MS, SETTLE_POLL_MS, SETTLE_STABLE_MS};
use crate::model::{
    format_overlay_label, format_window_list, snapshot_contains_text, snapshot_fingerprint,
    target_closed_snapshot, WindowInfo, GUIDE_WAIT_MAX_MS, POLL_INTERVAL_MS, WAIT_FOR_MAX_SECS,
};
#[cfg(windows)]
use crate::model::{is_browser_app, is_url_handoff_ready, window_matches_app_query};
use exec_core::engine::Backend;
use exec_core::policy::Config as PolicyConfig;
#[cfg(any(windows, test))]
use exec_core::types::Direction;
use exec_core::types::{Action, Mode, Outcome, Rect, Snapshot};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use crate::guide_overlay::GuideOverlay;
#[cfg(windows)]
use crate::uia_worker::{UiaError, UiaWorker};

/// Enable Per-Monitor DPI Awareness V2 on Windows (no-op on non-Windows hosts).
pub fn enable_per_monitor_dpi_aware() {
    #[cfg(windows)]
    crate::uia_worker::enable_per_monitor_dpi_aware();
}

/// Apply `WDA_EXCLUDEFROMCAPTURE` to a 0VR1D3 window handle on Windows.
/// Takes `hwnd` as `isize` so callers (like `src-tauri`, which depends on a different
/// `windows` crate version) do not need matching `HWND` wrapper types.
pub fn set_window_exclude_from_capture(hwnd: isize) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::uia_worker::set_window_exclude_from_capture(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Ok(())
    }
}

/// Read a window's physical-pixel screen bounds (`GetWindowRect`) on Windows.
pub fn get_window_rect(hwnd: isize) -> Result<Rect, String> {
    #[cfg(windows)]
    {
        crate::uia_worker::get_window_rect(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Err("get_window_rect is only supported on Windows".into())
    }
}

/// Handle owning the low-level input hook thread (no-op on non-Windows hosts).
pub struct InputHookHandle {
    #[cfg(windows)]
    _guard: crate::hooks::InputHookGuard,
}

/// Install `WH_KEYBOARD_LL` and `WH_MOUSE_LL` hooks on a dedicated Win32 thread.
/// On non-Windows hosts this returns a harmless no-op handle so builds stay uniform.
pub fn start_input_hooks() -> Result<InputHookHandle, String> {
    #[cfg(windows)]
    {
        let guard = crate::hooks::InputHookGuard::start()?;
        Ok(InputHookHandle { _guard: guard })
    }
    #[cfg(not(windows))]
    {
        Ok(InputHookHandle {})
    }
}

/// Wait until physical `Enter` and modifier keys (`Ctrl`, `Alt`, `Shift`, `Win`) are released
/// before arming `drive_active` (no-op on non-Windows hosts).
pub fn wait_until_start_keys_released() {
    #[cfg(windows)]
    crate::input_drive::wait_start_keys_released();
}

/// Wait up to 500 ms for physical mouse buttons and modifier keys to be released after
/// clicking Approve or Resume so the release never leaks into the target app (no-op on Linux).
pub fn wait_release_for_handoff() {
    #[cfg(windows)]
    crate::input_drive::wait_release_for_handoff();
}

/// Flush any buffered console keystrokes before interactive CLI approval prompts
/// so stray newlines never auto-decline (no-op on non-Windows hosts or redirected pipes).
pub fn flush_stdin_buffer() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{
            FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE,
        };
        if let Ok(handle) = unsafe { GetStdHandle(STD_INPUT_HANDLE) } {
            if !handle.is_invalid() {
                let _ = unsafe { FlushConsoleInputBuffer(handle) };
            }
        }
    }
}

/// Capture the currently focused external (non-0VR1D3) top-level HWND before showing
/// `CommandBarWindow` or `SettingsWindow`. Returns `None` if 0VR1D3 itself has focus
/// or on non-Windows hosts.
pub fn capture_foreground_external_hwnd() -> Option<isize> {
    #[cfg(windows)]
    {
        crate::uia_worker::capture_foreground_external_hwnd()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Bring a target HWND to the foreground with hung-window-safe `AttachThreadInput`
/// and 400 ms verification polling (error on non-Windows hosts).
pub fn force_foreground(hwnd: isize) -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::uia_worker::force_foreground(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        Err("force_foreground is only supported on Windows".into())
    }
}

/// Bring a target HWND to the foreground (no-op error on non-Windows hosts).
pub fn focus_window_hwnd(hwnd: isize) -> Result<(), String> {
    force_foreground(hwnd)
}

/// Format HWND, PID, Win32 class name, and title for diagnostics (e.g. M4 focus-theft reports).
pub fn describe_window_hwnd(hwnd: isize) -> String {
    #[cfg(windows)]
    {
        if hwnd == 0 {
            return "hwnd=0x0 (none)".into();
        }
        let info = crate::uia_worker::window_info_for_hwnd(hwnd, 0);
        let class = crate::uia_worker::window_class_for_hwnd(hwnd);
        format!(
            "hwnd={hwnd:#x} pid={} class={class:?} app={:?} title={:?}",
            info.pid, info.app, info.title
        )
    }
    #[cfg(not(windows))]
    {
        format!("hwnd={hwnd:#x} (non-Windows)")
    }
}

/// Enumerate visible top-level windows (empty on non-Windows hosts).
pub fn list_desktop_windows() -> Result<Vec<WindowInfo>, String> {
    #[cfg(windows)]
    {
        crate::uia_worker::enumerate_windows()
    }
    #[cfg(not(windows))]
    {
        Err("desktop window enumeration is only supported on Windows".into())
    }
}

/// Sleep in short slices so `cancel` stops waiting almost immediately.
fn sleep_interruptible(total: Duration, cancel: &AtomicBool) -> bool {
    let slice = Duration::from_millis(50);
    let start = Instant::now();
    while start.elapsed() < total {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        let remaining = total.saturating_sub(start.elapsed());
        thread::sleep(remaining.min(slice));
    }
    !cancel.load(Ordering::SeqCst)
}

#[cfg(windows)]
fn rect_center(r: &Rect) -> Option<(i32, i32)> {
    if r.w <= 0 || r.h <= 0 {
        return None;
    }
    Some((r.x.saturating_add(r.w / 2), r.y.saturating_add(r.h / 2)))
}

/// Full M1–M6 implementation of `exec_core::engine::Backend`.
pub struct WindowsBackend {
    policy: PolicyConfig,
    target_hwnd: Option<isize>,
    last_windows: Vec<WindowInfo>,
    last_capture: Option<CaptureMeta>,
    #[cfg(windows)]
    uia: UiaWorker,
    #[cfg(windows)]
    overlay: GuideOverlay,
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self::with_policy(PolicyConfig::default())
    }

    pub fn with_policy(policy: PolicyConfig) -> Self {
        enable_per_monitor_dpi_aware();
        Self {
            policy,
            target_hwnd: None,
            last_windows: Vec::new(),
            last_capture: None,
            #[cfg(windows)]
            uia: UiaWorker::new(),
            #[cfg(windows)]
            overlay: GuideOverlay::new(),
        }
    }

    /// Clear any previous target and lock onto the active non-own foreground window.
    pub fn capture_target_window(&mut self) -> Result<(), String> {
        self.target_hwnd = None;
        self.last_capture = None;
        #[cfg(windows)]
        {
            let hwnd = crate::uia_worker::pick_target_hwnd(None)?;
            self.target_hwnd = Some(hwnd);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err("capture_target_window is only supported on Windows".into())
        }
    }

    /// Explicitly target a specific top-level window handle (used by M4–M6 test runners).
    /// Clears cached screenshot metadata only when switching to a different window.
    pub fn set_target_hwnd(&mut self, hwnd: isize) {
        let next = if hwnd == 0 { None } else { Some(hwnd) };
        if self.target_hwnd != next {
            self.last_capture = None;
        }
        self.target_hwnd = next;
    }

    /// Return raw tracked target HWND (`None` until captured or on non-Windows).
    pub fn target_hwnd(&self) -> Option<isize> {
        self.target_hwnd
    }

    /// Return metadata for the most recent `screenshot` capture.
    pub fn last_capture_meta(&self) -> Option<CaptureMeta> {
        self.last_capture.clone()
    }

    /// Display the native `GuideOverlay` on a physical virtual-desktop rect.
    pub fn show_overlay(&self, rect: Rect, label: &str) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.overlay.show(rect, label)
        }
        #[cfg(not(windows))]
        {
            let _ = (rect, label);
            Err("GuideOverlay is only supported on Windows".into())
        }
    }

    /// Hide the native `GuideOverlay`.
    pub fn hide_overlay(&self) {
        #[cfg(windows)]
        self.overlay.hide();
    }

    /// Enumerate visible windows and store the numbered list for subsequent `focus_window`.
    pub fn list_windows(&mut self) -> Result<Vec<WindowInfo>, String> {
        let windows = list_desktop_windows()?;
        self.last_windows = windows.clone();
        Ok(windows)
    }

    /// Focus a numbered window from the most recent `list_windows` snapshot and track it.
    pub fn focus_window(&mut self, index: u32) -> Result<String, String> {
        if self.last_windows.is_empty() {
            self.last_windows = list_desktop_windows()?;
        }
        let Some(win) = self.last_windows.iter().find(|w| w.index == index).cloned() else {
            return Err(format!("no window with number {index}"));
        };
        if win.own_window || crate::model::is_window_blocked(&win, &self.policy) {
            return Err("cannot focus blocked or own window".into());
        }
        #[cfg(windows)]
        {
            crate::uia_worker::focus_hwnd(win.hwnd)?;
            if self.target_hwnd != Some(win.hwnd) {
                self.last_capture = None;
            }
            self.target_hwnd = Some(win.hwnd);
            crate::safety_state::global_safety().mark_launch_mouse_grace();
            Ok(format!(
                "focused window {}: {} ({})",
                win.index, win.title, win.app
            ))
        }
        #[cfg(not(windows))]
        {
            Err("focus_window is only supported on Windows".into())
        }
    }

    /// Poll `observe()` after an action until the screen fingerprint stays unchanged
    /// for 300 ms (at most 3 seconds). Returns the final settled fingerprint if observed.
    #[cfg(windows)]
    fn wait_until_settled(&mut self, cancel: &AtomicBool) -> Option<u64> {
        let start = Instant::now();
        let max_wait = Duration::from_millis(SETTLE_MAX_MS);
        let stable_needed = Duration::from_millis(SETTLE_STABLE_MS);
        let poll = Duration::from_millis(SETTLE_POLL_MS);

        let mut last_fp: Option<u64> = None;
        let mut stable_since = Instant::now();

        while start.elapsed() < max_wait {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(snap) = self.observe() {
                let fp = snapshot_fingerprint(&snap);
                if Some(fp) == last_fp {
                    if stable_since.elapsed() >= stable_needed {
                        return Some(fp);
                    }
                } else {
                    last_fp = Some(fp);
                    stable_since = Instant::now();
                }
            } else {
                break;
            }
            if !sleep_interruptible(poll, cancel) {
                break;
            }
        }
        last_fp
    }

    /// Settle after a mutating control action (`click`, `set_text`, `scroll`), returning
    /// `Outcome::NoChange` when the screen fingerprint did not change.
    #[cfg(windows)]
    fn finish_mutating_action(
        &mut self,
        before_fp: u64,
        note: String,
        cancel: &AtomicBool,
    ) -> Outcome {
        if let Some(after_fp) = self.wait_until_settled(cancel) {
            if after_fp == before_fp {
                return Outcome::NoChange;
            }
        }
        Outcome::Done(note)
    }

    fn perform_list_windows(&mut self) -> Outcome {
        match self.list_windows() {
            Ok(windows) => {
                let lines = format_window_list(&windows, &self.policy);
                if lines.is_empty() {
                    Outcome::Done("(no visible windows)".into())
                } else {
                    Outcome::Done(lines.join("\n"))
                }
            }
            Err(e) => Outcome::Failed(e),
        }
    }

    fn perform_wait_for(&mut self, text: &str, seconds: u8, cancel: &AtomicBool) -> Outcome {
        let cap = seconds.clamp(1, WAIT_FOR_MAX_SECS) as u64;
        let deadline = Instant::now() + Duration::from_secs(cap);
        let interval = Duration::from_millis(POLL_INTERVAL_MS);

        loop {
            if cancel.load(Ordering::SeqCst) {
                return Outcome::Failed("stopped by user".into());
            }
            match self.observe() {
                Ok(snap) => {
                    if snapshot_contains_text(&snap, text) {
                        return Outcome::Done(format!("found {text:?}"));
                    }
                }
                Err(e) => return Outcome::Failed(format!("observe failed while waiting: {e}")),
            }
            if Instant::now() >= deadline {
                return Outcome::Failed(format!("timed out waiting for {text:?}"));
            }
            if !sleep_interruptible(interval, cancel) {
                return Outcome::Failed("stopped by user".into());
            }
        }
    }

    fn perform_point_at(
        &mut self,
        element_id: u32,
        label: &str,
        snapshot: &Snapshot,
        mode: Mode,
        cancel: &AtomicBool,
    ) -> Outcome {
        let Some(el) = snapshot.element(element_id) else {
            return Outcome::Failed(format!("no element with number {element_id}"));
        };
        let display_label = format_overlay_label(element_id, label);
        if let Err(e) = self.show_overlay(el.rect.clone(), &display_label) {
            return Outcome::Failed(e);
        }

        if mode != Mode::Guide {
            self.hide_overlay();
            return Outcome::Done(format!("highlighted [{element_id}] {}", el.name));
        }

        let baseline = snapshot_fingerprint(snapshot);
        let deadline = Instant::now() + Duration::from_millis(GUIDE_WAIT_MAX_MS);
        let interval = Duration::from_millis(POLL_INTERVAL_MS);
        let mut outcome = Outcome::Failed("timed out waiting for screen change".into());

        while Instant::now() < deadline {
            if !sleep_interruptible(interval, cancel) {
                outcome = Outcome::Failed("stopped by user".into());
                break;
            }
            match self.observe() {
                Ok(next) => {
                    if snapshot_fingerprint(&next) != baseline {
                        outcome = Outcome::Done("screen changed".into());
                        break;
                    }
                }
                Err(e) => {
                    outcome = Outcome::Unknown(format!("observe failed during Guide wait: {e}"));
                    break;
                }
            }
        }

        self.hide_overlay();
        outcome
    }

    #[cfg(windows)]
    fn resolve_target_for_action(&mut self) -> Result<isize, String> {
        if let Some(prev) = self.target_hwnd {
            if !crate::uia_worker::is_valid_window_hwnd(prev) {
                self.target_hwnd = None;
                self.last_capture = None;
                return Err(
                    "target window closed; call list_windows, focus_window, or open_app".into(),
                );
            }
            return Ok(crate::uia_worker::resolve_active_dialog_hwnd(prev));
        }
        let hwnd = crate::uia_worker::pick_target_hwnd(None)?;
        self.target_hwnd = Some(hwnd);
        Ok(crate::uia_worker::resolve_active_dialog_hwnd(hwnd))
    }

    /// After UIA Invoke/Toggle/SelectionItem succeeds, poll up to 900 ms (every 150 ms)
    /// for either the UIA tree fingerprint or the focused element key to change before
    /// deciding the click had no effect. Never double-fires a second `SendInput` click.
    #[cfg(windows)]
    fn wait_for_click_effect(
        &mut self,
        hwnd: isize,
        before_fp: u64,
        before_focus: Option<&str>,
        cancel: &AtomicBool,
    ) -> bool {
        let start = Instant::now();
        let max_wait = Duration::from_millis(900);
        let poll = Duration::from_millis(150);

        while start.elapsed() < max_wait {
            if !sleep_interruptible(poll, cancel) {
                break;
            }
            if let Ok(Some(now_focus)) = self.uia.focused_element_key(hwnd, &self.policy) {
                if before_focus != Some(now_focus.as_str()) {
                    return true;
                }
            }
            if let Ok(snap) = self.observe() {
                if snapshot_fingerprint(&snap) != before_fp {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(windows)]
    fn perform_click(
        &mut self,
        element_id: u32,
        right: bool,
        double: bool,
        snapshot: &Snapshot,
        mode: Mode,
        cancel: &AtomicBool,
    ) -> Outcome {
        let Some(el) = snapshot.element(element_id) else {
            return Outcome::Failed(format!("no element with number {element_id}"));
        };
        if el.is_password {
            return Outcome::Failed("password field is blocked".into());
        }
        let hwnd = match self.resolve_target_for_action() {
            Ok(h) => h,
            Err(e) => return Outcome::Failed(e),
        };
        let before_fp = snapshot_fingerprint(snapshot);
        let before_focus = self
            .uia
            .focused_element_key(hwnd, &self.policy)
            .ok()
            .flatten();

        // Right-click and double-click always require real virtual mouse input (Drive only).
        if right || double {
            if mode != Mode::Drive {
                return Outcome::Failed("right/double click requires Drive mode".into());
            }
            return self.perform_drive_element_click(
                hwnd, &el.key, &el.rect, right, double, before_fp, cancel,
            );
        }

        // Background/UIA-first click (no mouse move, no focus theft).
        // Never fire both UIA Invoke and a second SendInput click when UIA changed or succeeded.
        match self.uia.invoke(hwnd, &el.key, &self.policy) {
            Ok(how) => {
                if self.wait_for_click_effect(hwnd, before_fp, before_focus.as_deref(), cancel) {
                    Outcome::Done(how)
                } else {
                    Outcome::NoChange
                }
            }
            Err(UiaError::Timeout(msg)) => Outcome::Unknown(msg),
            Err(UiaError::Failed(msg)) => {
                if mode != Mode::Drive {
                    return Outcome::Failed(msg);
                }
                self.perform_drive_element_click(
                    hwnd, &el.key, &el.rect, false, false, before_fp, cancel,
                )
            }
        }
    }

    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    fn perform_drive_element_click(
        &mut self,
        hwnd: isize,
        key: &str,
        rect: &Rect,
        right: bool,
        double: bool,
        before_fp: u64,
        cancel: &AtomicBool,
    ) -> Outcome {
        let Some((cx, cy)) = rect_center(rect) else {
            return Outcome::Failed("element has empty bounds".into());
        };
        if let Some(vis) = crate::uia_worker::visible_window_rect(hwnd) {
            if !crate::safety_state::rect_contains(&vis, cx, cy) {
                return Outcome::Failed("element center is outside target visible window".into());
            }
        }
        if let Err(e) = crate::input_drive::ensure_foreground_target(hwnd) {
            return Outcome::Failed(e);
        }
        match self.uia.hit_test(hwnd, key, cx, cy, &self.policy) {
            Ok(true) => {}
            Ok(false) => return Outcome::Failed("covered".into()),
            Err(UiaError::Timeout(msg)) => return Outcome::Unknown(msg),
            Err(UiaError::Failed(msg)) => return Outcome::Failed(msg),
        }
        if let Err(e) = crate::input_drive::click_at(hwnd, cx, cy, right, double, cancel) {
            return Outcome::Failed(e);
        }
        let desc = match (right, double) {
            (true, _) => "right-clicked",
            (false, true) => "double-clicked",
            (false, false) => "clicked",
        };
        self.finish_mutating_action(before_fp, desc.into(), cancel)
    }

    #[cfg(windows)]
    fn type_into_element_via_drive(
        &mut self,
        hwnd: isize,
        el: &exec_core::types::Element,
        text: &str,
        is_browser: bool,
        cancel: &AtomicBool,
    ) -> Outcome {
        if let Err(e) = crate::input_drive::ensure_foreground_target(hwnd) {
            return Outcome::Failed(e);
        }
        if is_browser {
            // For Chromium/browser ARIA combobox & contenteditable fields, always click the
            // visible center to focus reliably so web framework input events fire.
            let Some((cx, cy)) = rect_center(&el.rect) else {
                return Outcome::Failed("element has empty bounds".into());
            };
            match self.uia.hit_test(hwnd, &el.key, cx, cy, &self.policy) {
                Ok(true) => {}
                Ok(false) => return Outcome::Failed("covered".into()),
                Err(UiaError::Timeout(t)) => return Outcome::Unknown(t),
                Err(UiaError::Failed(e)) => return Outcome::Failed(e),
            }
            if let Err(e) = crate::input_drive::click_at(hwnd, cx, cy, false, false, cancel) {
                return Outcome::Failed(e);
            }
            let typed = crate::input_drive::replace_text_in_browser_via_drive(hwnd, text, cancel);
            return crate::model::classify_drive_typing_outcome(typed);
        }

        // Non-browser Drive fallback: focus via UIA SetFocus (or click if needed), Ctrl+A, BackSpace, type.
        let focused = self.uia.focus_element(hwnd, &el.key, &self.policy);
        if let Err(UiaError::Timeout(t)) = focused {
            return Outcome::Unknown(t);
        }
        if focused.is_err() {
            let Some((cx, cy)) = rect_center(&el.rect) else {
                return Outcome::Failed("element cannot be focused or clicked".into());
            };
            match self.uia.hit_test(hwnd, &el.key, cx, cy, &self.policy) {
                Ok(true) => {}
                Ok(false) => return Outcome::Failed("covered".into()),
                Err(UiaError::Timeout(t)) => return Outcome::Unknown(t),
                Err(UiaError::Failed(e)) => return Outcome::Failed(e),
            }
            if let Err(e) = crate::input_drive::click_at(hwnd, cx, cy, false, false, cancel) {
                return Outcome::Failed(e);
            }
        }
        let typed = crate::input_drive::replace_text_via_drive(hwnd, text, cancel);
        crate::model::classify_drive_typing_outcome(typed)
    }

    #[cfg(windows)]
    fn perform_set_text(
        &mut self,
        element_id: u32,
        text: &str,
        snapshot: &Snapshot,
        mode: Mode,
        cancel: &AtomicBool,
    ) -> Outcome {
        let Some(el) = snapshot.element(element_id) else {
            return Outcome::Failed(format!("no element with number {element_id}"));
        };
        if el.is_password {
            return Outcome::Failed("password field is blocked".into());
        }
        let hwnd = match self.resolve_target_for_action() {
            Ok(h) => h,
            Err(e) => return Outcome::Failed(e),
        };
        let before_fp = snapshot_fingerprint(snapshot);
        let is_browser = is_browser_app(&snapshot.app);

        // Browser processes in Drive mode NEVER trust Chromium ValuePattern blindly.
        if crate::model::should_prefer_drive_typing_for_set_text(&snapshot.app, mode) {
            return self.type_into_element_via_drive(hwnd, el, text, true, cancel);
        }

        // Background mode (or native non-browser Drive fast-path): try ValuePattern / WM_SETTEXT first.
        match self.uia.set_value(hwnd, &el.key, text, &self.policy) {
            Ok(note) => {
                if mode == Mode::Drive {
                    // Verify readback actually changed; if not, fall through IMMEDIATELY in the
                    // same step to real click + Ctrl+A + BackSpace + typing instead of NoChange.
                    let after_val = self
                        .uia
                        .read_value(hwnd, &el.key, &self.policy)
                        .ok()
                        .flatten();
                    if crate::model::value_readback_matches(
                        el.value.as_deref(),
                        after_val.as_deref(),
                        text,
                    ) {
                        return Outcome::Done(note);
                    }
                    return self.type_into_element_via_drive(hwnd, el, text, is_browser, cancel);
                }
                self.finish_mutating_action(before_fp, note, cancel)
            }
            Err(UiaError::Timeout(msg)) => Outcome::Unknown(msg),
            Err(UiaError::Failed(msg)) => {
                if mode != Mode::Drive {
                    return Outcome::Failed(msg);
                }
                self.type_into_element_via_drive(hwnd, el, text, is_browser, cancel)
            }
        }
    }

    #[cfg(windows)]
    fn perform_scroll(
        &mut self,
        element_id: u32,
        direction: Direction,
        snapshot: &Snapshot,
        mode: Mode,
        cancel: &AtomicBool,
    ) -> Outcome {
        let Some(el) = snapshot.element(element_id) else {
            return Outcome::Failed(format!("no element with number {element_id}"));
        };
        let hwnd = match self.resolve_target_for_action() {
            Ok(h) => h,
            Err(e) => return Outcome::Failed(e),
        };
        let before_fp = snapshot_fingerprint(snapshot);

        // Background/UIA-first: ScrollPattern without moving mouse.
        match self.uia.scroll(hwnd, &el.key, direction, &self.policy) {
            Ok(note) => self.finish_mutating_action(before_fp, note, cancel),
            Err(UiaError::Timeout(msg)) => Outcome::Unknown(msg),
            Err(UiaError::Failed(msg)) => {
                if mode != Mode::Drive {
                    return Outcome::Failed(msg);
                }
                let Some((cx, cy)) = rect_center(&el.rect) else {
                    return Outcome::Failed("element has empty bounds".into());
                };
                if let Err(e) = crate::input_drive::scroll_wheel(hwnd, cx, cy, direction, cancel) {
                    return Outcome::Failed(e);
                }
                self.finish_mutating_action(before_fp, "scrolled via mouse wheel".into(), cancel)
            }
        }
    }

    #[cfg(windows)]
    fn perform_press_keys(&mut self, keys: &str, mode: Mode, cancel: &AtomicBool) -> Outcome {
        if mode != Mode::Drive {
            return Outcome::Failed("press_keys requires Drive mode".into());
        }
        let hwnd = match self.resolve_target_for_action() {
            Ok(h) => h,
            Err(e) => return Outcome::Failed(e),
        };
        match crate::input_drive::press_key_chord(hwnd, keys, cancel) {
            Ok(()) => {
                let _ = self.wait_until_settled(cancel);
                Outcome::Done(format!("pressed {keys}"))
            }
            Err(e) => Outcome::Failed(e),
        }
    }

    /// Poll up to 1.5s (every 150 ms) after `open_app` until a newly launched WinUI/XAML window
    /// (e.g. Windows Settings) exposes at least 3 visible interactive UIA controls.
    #[cfg(windows)]
    fn wait_for_window_controls(&mut self, hwnd: isize, cancel: &AtomicBool) {
        let deadline = Instant::now() + Duration::from_millis(1_500);
        let poll = Duration::from_millis(150);
        let is_interactive = |role: &str| {
            matches!(
                role,
                "button"
                    | "edit"
                    | "combobox"
                    | "hyperlink"
                    | "menuitem"
                    | "checkbox"
                    | "radiobutton"
                    | "tabitem"
                    | "listitem"
                    | "treeitem"
                    | "slider"
                    | "spinner"
                    | "splitbutton"
                    | "document"
                    | "dataitem"
            )
        };
        while Instant::now() < deadline {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            if let Ok(snap) = self.uia.observe(hwnd, &self.policy) {
                let interactive_count = snap
                    .elements
                    .iter()
                    .filter(|e| is_interactive(&e.role))
                    .count();
                if interactive_count >= 3 {
                    return;
                }
            }
            if !sleep_interruptible(poll, cancel) {
                return;
            }
        }
    }

    #[cfg(windows)]
    fn perform_open_app(&mut self, name: &str, cancel: &AtomicBool) -> Outcome {
        let before: std::collections::HashSet<isize> = crate::uia_worker::enumerate_windows()
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.hwnd)
            .collect();

        let launched_name = match crate::shell_apps::open_app_by_name(name) {
            Ok(n) => n,
            Err(e) => return Outcome::Failed(e),
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !sleep_interruptible(Duration::from_millis(200), cancel) {
                return Outcome::Failed("stopped by user".into());
            }
            if let Ok(windows) = crate::uia_worker::enumerate_windows() {
                // 1) Prefer a newly appeared window matching the launched app name or query.
                if let Some(new_match) = windows.iter().find(|w| {
                    !w.own_window
                        && !crate::model::is_window_blocked(w, &self.policy)
                        && !before.contains(&w.hwnd)
                        && (window_matches_app_query(w, &launched_name)
                            || window_matches_app_query(w, name))
                }) {
                    let hwnd = new_match.hwnd;
                    let app = new_match.app.clone();
                    self.target_hwnd = Some(hwnd);
                    self.last_capture = None;
                    let _ = crate::uia_worker::focus_hwnd(hwnd);
                    self.wait_for_window_controls(hwnd, cancel);
                    crate::safety_state::global_safety().mark_launch_mouse_grace();
                    return Outcome::Done(format!("opened {launched_name} ({app})"));
                }
                // 2) Otherwise accept any newly appeared eligible window.
                if let Some(new_win) = windows.iter().find(|w| {
                    !w.own_window
                        && !crate::model::is_window_blocked(w, &self.policy)
                        && !before.contains(&w.hwnd)
                }) {
                    let hwnd = new_win.hwnd;
                    let app = new_win.app.clone();
                    self.target_hwnd = Some(hwnd);
                    self.last_capture = None;
                    let _ = crate::uia_worker::focus_hwnd(hwnd);
                    self.wait_for_window_controls(hwnd, cancel);
                    crate::safety_state::global_safety().mark_launch_mouse_grace();
                    return Outcome::Done(format!("opened {launched_name} ({app})"));
                }
                // 3) If the app reused an existing window, switch target and bring it forward.
                if let Some(existing) = windows.iter().find(|w| {
                    !w.own_window
                        && !crate::model::is_window_blocked(w, &self.policy)
                        && (window_matches_app_query(w, &launched_name)
                            || window_matches_app_query(w, name))
                }) {
                    let hwnd = existing.hwnd;
                    let app = existing.app.clone();
                    self.target_hwnd = Some(hwnd);
                    self.last_capture = None;
                    let _ = crate::uia_worker::focus_hwnd(hwnd);
                    self.wait_for_window_controls(hwnd, cancel);
                    crate::safety_state::global_safety().mark_launch_mouse_grace();
                    return Outcome::Done(format!("switched to {launched_name} ({app})"));
                }
            }
        }
        crate::safety_state::global_safety().mark_launch_mouse_grace();
        Outcome::Done(format!("launched {launched_name} (window not yet visible)"))
    }

    #[cfg(windows)]
    fn wait_for_browser_url_handoff(
        &mut self,
        browser_hwnd: isize,
        before_title: Option<&str>,
        url: &str,
        cancel: &AtomicBool,
    ) -> WindowInfo {
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut latest = crate::uia_worker::window_info_for_hwnd(browser_hwnd, 1);
        while Instant::now() < deadline {
            if is_url_handoff_ready(&latest.title, before_title, url) {
                return latest;
            }
            if !sleep_interruptible(Duration::from_millis(200), cancel) {
                break;
            }
            latest = crate::uia_worker::window_info_for_hwnd(browser_hwnd, 1);
        }
        latest
    }

    #[cfg(windows)]
    fn perform_open_url(&mut self, url: &str, cancel: &AtomicBool) -> Outcome {
        let before_windows = crate::uia_worker::enumerate_windows().unwrap_or_default();
        let before: std::collections::HashSet<isize> =
            before_windows.iter().map(|w| w.hwnd).collect();
        let before_titles: std::collections::HashMap<isize, String> = before_windows
            .into_iter()
            .map(|w| (w.hwnd, w.title))
            .collect();
        let before_fg = crate::uia_worker::capture_foreground_external_hwnd();

        if let Err(e) = crate::shell_apps::open_http_url(url) {
            return Outcome::Failed(e);
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut target_browser: Option<(isize, Option<String>)> = None;
        let mut last_windows = Vec::new();
        while Instant::now() < deadline {
            if !sleep_interruptible(Duration::from_millis(200), cancel) {
                return Outcome::Failed("stopped by user".into());
            }
            if let Ok(windows) = crate::uia_worker::enumerate_windows() {
                // 1) Prefer a newly opened browser window.
                if let Some(new_browser) = windows.iter().find(|w| {
                    !w.own_window
                        && !crate::model::is_window_blocked(w, &self.policy)
                        && !before.contains(&w.hwnd)
                        && is_browser_app(&w.app)
                }) {
                    target_browser = Some((new_browser.hwnd, None));
                    break;
                }
                // 2) Or the foreground window switched to a browser (reused tab/window).
                if let Some(fg) = crate::uia_worker::capture_foreground_external_hwnd() {
                    if Some(fg) != before_fg {
                        let info = crate::uia_worker::window_info_for_hwnd(fg, 1);
                        if !info.own_window
                            && !crate::model::is_window_blocked(&info, &self.policy)
                            && is_browser_app(&info.app)
                        {
                            let prev_title = before_titles.get(&fg).cloned();
                            target_browser = Some((fg, prev_title));
                            break;
                        }
                    }
                }
                // 3) Or an already-open browser window updated its title for this URL.
                if let Some(updated) = windows.iter().find(|w| {
                    !w.own_window
                        && !crate::model::is_window_blocked(w, &self.policy)
                        && is_browser_app(&w.app)
                        && is_url_handoff_ready(
                            &w.title,
                            before_titles.get(&w.hwnd).map(String::as_str),
                            url,
                        )
                }) {
                    let prev_title = before_titles.get(&updated.hwnd).cloned();
                    target_browser = Some((updated.hwnd, prev_title));
                    break;
                }
                last_windows = windows;
            }
        }
        if target_browser.is_none() {
            if let Some(browser) = last_windows.iter().find(|w| {
                !w.own_window
                    && !crate::model::is_window_blocked(w, &self.policy)
                    && is_browser_app(&w.app)
            }) {
                let prev_title = before_titles.get(&browser.hwnd).cloned();
                target_browser = Some((browser.hwnd, prev_title));
            }
        }

        if let Some((hwnd, prev_title)) = target_browser {
            self.target_hwnd = Some(hwnd);
            self.last_capture = None;
            let _ = crate::uia_worker::focus_hwnd(hwnd);
            let info = self.wait_for_browser_url_handoff(hwnd, prev_title.as_deref(), url, cancel);
            crate::safety_state::global_safety().mark_launch_mouse_grace();
            return Outcome::Done(format!("opened URL {url} in {} — {}", info.app, info.title));
        }

        crate::safety_state::global_safety().mark_launch_mouse_grace();
        Outcome::Done(format!("opened URL {url}"))
    }

    #[cfg(windows)]
    fn perform_screenshot(&mut self) -> Outcome {
        let hwnd = match self.resolve_target_for_action() {
            Ok(h) => h,
            Err(e) => return Outcome::Failed(e),
        };
        let info = crate::uia_worker::window_info_for_hwnd(hwnd, 1);
        if info.own_window || info.elevated || crate::model::is_window_blocked(&info, &self.policy)
        {
            return Outcome::Failed("cannot screenshot blocked, elevated, or own window".into());
        }
        match crate::wgc_capture::capture_window_png(hwnd) {
            Ok((png_bytes, meta)) => {
                self.last_capture = Some(meta);
                Outcome::Image(png_bytes)
            }
            Err(e) => Outcome::Failed(e),
        }
    }

    #[cfg(windows)]
    fn perform_click_point(
        &mut self,
        shot_x: i32,
        shot_y: i32,
        mode: Mode,
        cancel: &AtomicBool,
    ) -> Outcome {
        if mode != Mode::Drive {
            return Outcome::Failed("click_point requires Drive mode".into());
        }
        let Some(meta) = self.last_capture.as_ref() else {
            return Outcome::Failed("no screenshot captured yet (call screenshot first)".into());
        };
        let (sx, sy) = match meta.to_screen_point(shot_x, shot_y) {
            Ok(pt) => pt,
            Err(e) => return Outcome::Failed(e),
        };
        let hwnd = match self.resolve_target_for_action() {
            Ok(h) => h,
            Err(e) => return Outcome::Failed(e),
        };
        if let Some(vis) = crate::uia_worker::visible_window_rect(hwnd) {
            if !crate::safety_state::rect_contains(&vis, sx, sy) {
                return Outcome::Failed(format!(
                    "click point ({sx}, {sy}) is outside target visible window"
                ));
            }
        }
        if let Err(e) = crate::input_drive::ensure_foreground_target(hwnd) {
            return Outcome::Failed(e);
        }
        if !crate::uia_worker::point_belongs_to_window(hwnd, sx, sy) {
            return Outcome::Failed("covered".into());
        }
        match crate::input_drive::click_at(hwnd, sx, sy, false, false, cancel) {
            Ok(()) => {
                let _ = self.wait_until_settled(cancel);
                Outcome::Done(format!("clicked point ({sx}, {sy})"))
            }
            Err(e) => Outcome::Failed(e),
        }
    }

    #[cfg(not(windows))]
    fn non_windows_error(&self, action: &Action, mode: Mode) -> Outcome {
        match action {
            Action::PressKeys { .. } | Action::ClickPoint { .. } if mode != Mode::Drive => {
                Outcome::Failed("action requires Drive mode".into())
            }
            Action::Click { right: true, .. } | Action::Click { double: true, .. }
                if mode != Mode::Drive =>
            {
                Outcome::Failed("right/double click requires Drive mode".into())
            }
            _ => Outcome::Failed(format!("{action:?} is only supported on Windows")),
        }
    }
}

impl Drop for WindowsBackend {
    fn drop(&mut self) {
        self.hide_overlay();
    }
}

impl Backend for WindowsBackend {
    fn observe(&mut self) -> Result<Snapshot, String> {
        #[cfg(windows)]
        {
            if let Some(prev) = self.target_hwnd {
                if !crate::uia_worker::is_valid_window_hwnd(prev) {
                    // Graceful target recovery: clear closed handle and let the planner
                    // call list_windows / focus_window / open_app instead of crashing.
                    self.target_hwnd = None;
                    self.last_capture = None;
                    return Ok(target_closed_snapshot());
                }
                let active = crate::uia_worker::resolve_active_dialog_hwnd(prev);
                return self.uia.observe(active, &self.policy);
            }
            match crate::uia_worker::pick_target_hwnd(None) {
                Ok(hwnd) => {
                    self.target_hwnd = Some(hwnd);
                    let active = crate::uia_worker::resolve_active_dialog_hwnd(hwnd);
                    self.uia.observe(active, &self.policy)
                }
                Err(e) if e.contains("no eligible target window") => Ok(target_closed_snapshot()),
                Err(e) => Err(e),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = target_closed_snapshot();
            Err("UIA observe() is only supported on Windows".into())
        }
    }

    fn perform(
        &mut self,
        action: &Action,
        snapshot: &Snapshot,
        mode: Mode,
        cancel: &AtomicBool,
    ) -> Outcome {
        match action {
            Action::ListWindows => self.perform_list_windows(),
            Action::FocusWindow { window } => match self.focus_window(*window) {
                Ok(msg) => Outcome::Done(msg),
                Err(e) => Outcome::Failed(e),
            },
            Action::WaitFor { text, seconds } => self.perform_wait_for(text, *seconds, cancel),
            Action::PointAt { element, label } => {
                self.perform_point_at(*element, label, snapshot, mode, cancel)
            }
            #[cfg(windows)]
            Action::Click {
                element,
                right,
                double,
            } => self.perform_click(*element, *right, *double, snapshot, mode, cancel),
            #[cfg(windows)]
            Action::SetText { element, text } => {
                self.perform_set_text(*element, text, snapshot, mode, cancel)
            }
            #[cfg(windows)]
            Action::Scroll { element, direction } => {
                self.perform_scroll(*element, *direction, snapshot, mode, cancel)
            }
            #[cfg(windows)]
            Action::PressKeys { keys } => self.perform_press_keys(keys, mode, cancel),
            #[cfg(windows)]
            Action::OpenApp { name } => self.perform_open_app(name, cancel),
            #[cfg(windows)]
            Action::OpenUrl { url } => self.perform_open_url(url, cancel),
            #[cfg(windows)]
            Action::Screenshot => self.perform_screenshot(),
            #[cfg(windows)]
            Action::ClickPoint { x, y } => self.perform_click_point(*x, *y, mode, cancel),
            #[cfg(not(windows))]
            other => self.non_windows_error(other, mode),
            #[cfg(windows)]
            Action::AskUser { .. } | Action::Finish { .. } => {
                Outcome::Failed("handled by engine::run".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::finalize_snapshot;
    use exec_core::engine::{self, Human, Planner, TaskResult, Turn};
    use exec_core::types::Element;

    #[test]
    fn windows_backend_enforces_drive_mode_gates_and_clean_non_windows_errors() {
        let mut backend = WindowsBackend::new();
        let snap = Snapshot {
            app: "notepad.exe".into(),
            title: "Untitled".into(),
            elements: vec![Element {
                id: 1,
                key: "42.1".into(),
                role: "button".into(),
                name: "Save".into(),
                enabled: true,
                rect: Rect {
                    x: 10,
                    y: 20,
                    w: 80,
                    h: 28,
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);

        // PressKeys, ClickPoint, and right/double clicks must require Drive mode.
        assert!(matches!(
            backend.perform(
                &Action::PressKeys {
                    keys: "ctrl+s".into()
                },
                &snap,
                Mode::Background,
                &cancel
            ),
            Outcome::Failed(ref m) if m.contains("Drive mode")
        ));
        assert!(matches!(
            backend.perform(
                &Action::ClickPoint { x: 20, y: 30 },
                &snap,
                Mode::Background,
                &cancel
            ),
            Outcome::Failed(ref m) if m.contains("Drive mode")
        ));
        assert!(matches!(
            backend.perform(
                &Action::Click {
                    element: 1,
                    right: true,
                    double: false
                },
                &snap,
                Mode::Background,
                &cancel
            ),
            Outcome::Failed(ref m) if m.contains("Drive mode")
        ));

        // On Linux, Windows-only actions fail cleanly (never panic or fake success).
        #[cfg(not(windows))]
        for action in [
            Action::Click {
                element: 1,
                right: false,
                double: false,
            },
            Action::SetText {
                element: 1,
                text: "hi".into(),
            },
            Action::Scroll {
                element: 1,
                direction: Direction::Down,
            },
            Action::OpenApp {
                name: "notepad".into(),
            },
            Action::OpenUrl {
                url: "https://example.com".into(),
            },
            Action::Screenshot,
        ] {
            assert!(
                matches!(
                    backend.perform(&action, &snap, Mode::Drive, &cancel),
                    Outcome::Failed(_)
                ),
                "expected clean Failed on non-Windows for {action:?}"
            );
        }
    }

    #[test]
    fn settle_helper_and_capture_meta_initialized() {
        let mut backend = WindowsBackend::new();
        assert_eq!(backend.target_hwnd(), None);
        assert!(backend.last_capture_meta().is_none());

        let meta = CaptureMeta::from_dimensions(
            Rect {
                x: 100,
                y: 80,
                w: 1520,
                h: 952,
            },
            1520,
            952,
        )
        .unwrap();
        backend.set_target_hwnd(0x1234);
        backend.last_capture = Some(meta);

        // Re-targeting the same HWND preserves screenshot metadata (e.g., re-focusing Paint).
        backend.set_target_hwnd(0x1234);
        assert!(backend.last_capture_meta().is_some());

        // Switching to a different HWND or clearing target invalidates stale capture metadata.
        backend.set_target_hwnd(0x5678);
        assert!(backend.last_capture_meta().is_none());
        backend.last_capture = CaptureMeta::from_dimensions(
            Rect {
                x: 0,
                y: 0,
                w: 800,
                h: 600,
            },
            800,
            600,
        );
        backend.set_target_hwnd(0);
        assert!(backend.last_capture_meta().is_none());
    }

    struct FakeGuideBackend {
        screens: Vec<Snapshot>,
        reads: usize,
        pointed: Vec<(u32, String)>,
        other_actions: usize,
    }

    impl Backend for FakeGuideBackend {
        fn observe(&mut self) -> Result<Snapshot, String> {
            let idx = self.reads.min(self.screens.len() - 1);
            self.reads += 1;
            Ok(self.screens[idx].clone())
        }

        fn perform(
            &mut self,
            a: &Action,
            snap: &Snapshot,
            mode: Mode,
            _cancel: &AtomicBool,
        ) -> Outcome {
            match a {
                Action::PointAt { element, label } => {
                    assert_eq!(mode, Mode::Guide);
                    assert!(snap.element(*element).is_some());
                    self.pointed.push((*element, label.clone()));
                    Outcome::Done("screen changed".into())
                }
                _ => {
                    self.other_actions += 1;
                    Outcome::Failed("unexpected action".into())
                }
            }
        }
    }

    struct SeqPlanner(std::collections::VecDeque<Action>);
    impl Planner for SeqPlanner {
        fn outline(&mut self, _goal: &str, _screen: &Snapshot) -> Vec<String> {
            vec!["Find Save button".into()]
        }
        fn next_action(&mut self, _turn: &Turn) -> Result<Action, String> {
            self.0
                .pop_front()
                .ok_or_else(|| "no more actions".to_string())
        }
    }

    struct SilentHuman(Vec<String>);
    impl Human for SilentHuman {
        fn approve(&mut self, _: &str, _: &str) -> bool {
            false
        }
        fn ask(&mut self, _: &str) -> Option<String> {
            None
        }
        fn notify(&mut self, line: &str) {
            self.0.push(line.to_string());
        }
    }

    #[test]
    fn dry_run_and_guide_engine_integration() {
        let initial = finalize_snapshot(Snapshot {
            app: "notepad.exe".into(),
            title: "Untitled - Notepad".into(),
            elements: vec![Element {
                id: 99,
                key: "42.7".into(),
                role: "button".into(),
                name: "Save".into(),
                enabled: true,
                rect: Rect {
                    x: -800,
                    y: 120,
                    w: 90,
                    h: 32,
                },
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(initial.elements[0].id, 1);

        // 1) DryRun reports planned action and executes nothing.
        let mut dry_backend = FakeGuideBackend {
            screens: vec![initial.clone()],
            reads: 0,
            pointed: Vec::new(),
            other_actions: 0,
        };
        let mut dry_planner = SeqPlanner(
            [Action::PointAt {
                element: 1,
                label: "Click Save".into(),
            }]
            .into(),
        );
        let mut human = SilentHuman(Vec::new());
        let dry_res = engine::run(
            "Save the file",
            Mode::DryRun,
            &mut dry_backend,
            &mut dry_planner,
            &mut human,
            &PolicyConfig::default(),
            &AtomicBool::new(false),
        );
        assert!(matches!(dry_res, TaskResult::Done(ref s) if s.starts_with("would ")));
        assert!(dry_backend.pointed.is_empty());
        assert_eq!(dry_backend.other_actions, 0);

        // 2) Guide mode refuses Click, then succeeds on PointAt -> Finish.
        let mut guide_backend = FakeGuideBackend {
            screens: vec![initial],
            reads: 0,
            pointed: Vec::new(),
            other_actions: 0,
        };
        let mut guide_planner = SeqPlanner(
            [
                Action::Click {
                    element: 1,
                    right: false,
                    double: false,
                },
                Action::PointAt {
                    element: 1,
                    label: "Click Save".into(),
                },
                Action::Finish {
                    success: true,
                    summary: "guided".into(),
                },
            ]
            .into(),
        );
        let guide_res = engine::run(
            "Save the file",
            Mode::Guide,
            &mut guide_backend,
            &mut guide_planner,
            &mut human,
            &PolicyConfig::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(guide_res, TaskResult::Done("guided".into()));
        assert_eq!(guide_backend.pointed, vec![(1, "Click Save".into())]);
        assert_eq!(guide_backend.other_actions, 0);
    }
}

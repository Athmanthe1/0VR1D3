//! Cross-platform `WindowsBackend` implementing `exec_core::engine::Backend`.
//!
//! **Step 4 (M1–M2) safety scope:** Strictly read-only observation (`observe`,
//! `list_windows`, `wait_for`), window targeting (`focus_window`), and click-through
//! `GuideOverlay` highlighting (`point_at`). Real mouse/keyboard input (`SendInput`),
//! UIA invoke/set_value patterns, `ShellExecute`, and screenshots are NOT wired here.

use crate::model::{
    format_overlay_label, format_window_list, snapshot_contains_text, snapshot_fingerprint,
    WindowInfo, GUIDE_WAIT_MAX_MS, POLL_INTERVAL_MS, WAIT_FOR_MAX_SECS,
};
use exec_core::engine::Backend;
use exec_core::policy::Config as PolicyConfig;
use exec_core::types::{Action, Mode, Outcome, Rect, Snapshot};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use crate::guide_overlay::GuideOverlay;
#[cfg(windows)]
use crate::uia_worker::UiaWorker;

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

/// Read-only M1/M2 implementation of `exec_core::engine::Backend`.
pub struct WindowsBackend {
    policy: PolicyConfig,
    target_hwnd: Option<isize>,
    last_windows: Vec<WindowInfo>,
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
            #[cfg(windows)]
            uia: UiaWorker::new(),
            #[cfg(windows)]
            overlay: GuideOverlay::new(),
        }
    }

    /// Clear any previous target and lock onto the active non-own foreground window.
    pub fn capture_target_window(&mut self) -> Result<(), String> {
        self.target_hwnd = None;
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

    /// Return raw tracked target HWND (`None` until captured or on non-Windows).
    pub fn target_hwnd(&self) -> Option<isize> {
        self.target_hwnd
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
            self.target_hwnd = Some(win.hwnd);
            Ok(format!("focused {} ({})", win.index, win.app))
        }
        #[cfg(not(windows))]
        {
            Err("focus_window is only supported on Windows".into())
        }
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
            let hwnd = crate::uia_worker::pick_target_hwnd(self.target_hwnd)?;
            self.target_hwnd = Some(hwnd);
            self.uia.observe(hwnd, &self.policy)
        }
        #[cfg(not(windows))]
        {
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
            _ => Outcome::Failed(
                "action is disabled in Step 4 (read-only M1/M2 build; no SendInput or UIA writes)"
                    .into(),
            ),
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
    fn windows_backend_blocks_write_actions_in_step_4() {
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
            Action::PressKeys {
                keys: "ctrl+s".into(),
            },
            Action::ClickPoint { x: 20, y: 30 },
            Action::OpenApp {
                name: "notepad".into(),
            },
            Action::OpenUrl {
                url: "https://example.com".into(),
            },
            Action::Screenshot,
        ] {
            let outcome = backend.perform(&action, &snap, Mode::Drive, &cancel);
            assert!(
                matches!(outcome, Outcome::Failed(ref msg) if msg.contains("disabled in Step 4")),
                "expected Step 4 block for {action:?}, got {outcome:?}"
            );
        }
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

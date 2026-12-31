//! Lock-free safety state shared between Win32 low-level input hooks, the execution
//! engine, and the physical approval card gate (Spec M3).
//!
//! Every method called from `WH_KEYBOARD_LL` / `WH_MOUSE_LL` callbacks is strictly
//! non-blocking, lock-free, and allocation-free.

use exec_core::types::Rect;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;

/// Unique `dwExtraInfo` tag stamped onto 0VR1D3's own future synthetic inputs.
#[cfg(target_pointer_width = "64")]
pub const OVR1D3_EXTRA_INFO: usize = 0x3056_5231_4433_0001;
#[cfg(not(target_pointer_width = "64"))]
pub const OVR1D3_EXTRA_INFO: usize = 0x5231_4433;

/// Win32 virtual-key code for Escape.
pub const VK_ESCAPE_CODE: u32 = 0x1B;
/// Maximum interval between two physical `Esc` presses to trigger the kill switch.
pub const DOUBLE_ESC_WINDOW_MS: u64 = 500;
/// Maximum age of a physical mouse click accepted by the approval gate.
pub const PHYSICAL_CLICK_WINDOW_MS: u64 = 500;
/// Auto-decline timeout for the approval card (enforced in Rust).
pub const APPROVAL_TIMEOUT_SECS: u64 = 60;
/// Physical mouse movement deadzone (pixels) before pausing `Drive` mode, ignoring
/// tiny optical sensor jitter.
pub const MOUSE_PAUSE_DEADZONE_PX: i32 = 8;

/// Normalized mouse event kind passed from `WH_MOUSE_LL` into `SafetyState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    LeftDown,
    LeftUp,
    Move,
    Other,
}

/// Verdict returned by [`SafetyState::verify_physical_click`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicalClickVerdict {
    Accepted { x: i32, y: i32, age_ms: u64 },
    NoPhysicalClick,
    Stale { age_ms: u64 },
    SyntheticMoreRecent,
    OutsideBounds { x: i32, y: i32 },
    AlreadyConsumed,
}

/// Returns `true` only when a keyboard event did not come from software injection
/// and does not carry `OVR1D3_EXTRA_INFO`.
#[inline]
pub fn is_physical_keyboard_event(
    flags: u32,
    injected_flag: u32,
    lower_il_injected_flag: u32,
    extra_info: usize,
) -> bool {
    (flags & (injected_flag | lower_il_injected_flag)) == 0 && extra_info != OVR1D3_EXTRA_INFO
}

/// Returns `true` only when a mouse event did not come from software injection
/// and does not carry `OVR1D3_EXTRA_INFO`.
#[inline]
pub fn is_physical_mouse_event(
    flags: u32,
    injected_flag: u32,
    lower_il_injected_flag: u32,
    extra_info: usize,
) -> bool {
    (flags & (injected_flag | lower_il_injected_flag)) == 0 && extra_info != OVR1D3_EXTRA_INFO
}

/// Inclusive left/top, exclusive right/bottom physical-pixel bounds check.
#[inline]
pub fn rect_contains(rect: &Rect, x: i32, y: i32) -> bool {
    rect.w > 0
        && rect.h > 0
        && x >= rect.x
        && x < rect.x.saturating_add(rect.w)
        && y >= rect.y
        && y < rect.y.saturating_add(rect.h)
}

#[inline]
fn pack_point(x: i32, y: i32) -> u64 {
    ((x as u32 as u64) << 32) | (y as u32 as u64)
}

#[inline]
fn unpack_point(packed: u64) -> (i32, i32) {
    let x = (packed >> 32) as u32 as i32;
    let y = (packed & 0xFFFF_FFFF) as u32 as i32;
    (x, y)
}

/// Lock-free, single-writer SeqLock slot storing `(x, y, timestamp_ms)` for a mouse event.
///
/// The hook thread is the sole writer (never blocks). Readers retry on odd/changing
/// sequence numbers so `(x, y, ts)` is never torn across concurrent reads.
struct AtomicMouseSample {
    seq: AtomicU64,
    point: AtomicU64,
    ts_plus_one: AtomicU64,
}

impl AtomicMouseSample {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            point: AtomicU64::new(0),
            ts_plus_one: AtomicU64::new(0),
        }
    }

    #[inline]
    fn store(&self, x: i32, y: i32, now_ms: u64) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
        self.point.store(pack_point(x, y), Ordering::Relaxed);
        self.ts_plus_one
            .store(now_ms.saturating_add(1), Ordering::Release);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    #[inline]
    fn load(&self) -> Option<(i32, i32, u64)> {
        for _ in 0..8 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let ts1 = self.ts_plus_one.load(Ordering::Relaxed);
            let pt = self.point.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                if ts1 == 0 {
                    return None;
                }
                let (x, y) = unpack_point(pt);
                return Some((x, y, ts1 - 1));
            }
        }
        None
    }
}

/// Process-wide lock-free safety state driven by low-level hooks.
pub struct SafetyState {
    cancel: AtomicBool,
    paused: AtomicBool,
    drive_active: AtomicBool,
    approval_active: AtomicBool,
    approval_esc_declined: AtomicBool,
    stop_vk_code: AtomicU32,
    last_esc_plus_one: AtomicU64,
    last_cancel_ms_plus_one: AtomicU64,
    last_synth_mouse_plus_one: AtomicU64,
    last_consumed_click_plus_one: AtomicU64,
    rejected_synthetic_clicks: AtomicU64,
    drive_anchor_set: AtomicBool,
    drive_anchor_point: AtomicU64,
    phys_down: AtomicMouseSample,
    phys_up: AtomicMouseSample,
}

impl Default for SafetyState {
    fn default() -> Self {
        Self::new()
    }
}

impl SafetyState {
    pub const fn new() -> Self {
        Self {
            cancel: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            drive_active: AtomicBool::new(false),
            approval_active: AtomicBool::new(false),
            approval_esc_declined: AtomicBool::new(false),
            stop_vk_code: AtomicU32::new(0),
            last_esc_plus_one: AtomicU64::new(0),
            last_cancel_ms_plus_one: AtomicU64::new(0),
            last_synth_mouse_plus_one: AtomicU64::new(0),
            last_consumed_click_plus_one: AtomicU64::new(0),
            rejected_synthetic_clicks: AtomicU64::new(0),
            drive_anchor_set: AtomicBool::new(false),
            drive_anchor_point: AtomicU64::new(0),
            phys_down: AtomicMouseSample::new(),
            phys_up: AtomicMouseSample::new(),
        }
    }

    /// Reference to the kill-switch flag passed directly into `exec_core::engine::run`.
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn is_drive_active(&self) -> bool {
        self.drive_active.load(Ordering::Acquire)
    }

    pub fn is_approval_active(&self) -> bool {
        self.approval_active.load(Ordering::Acquire)
    }

    pub fn take_approval_esc_declined(&self) -> bool {
        self.approval_esc_declined.swap(false, Ordering::AcqRel)
    }

    pub fn rejected_synthetic_clicks(&self) -> u64 {
        self.rejected_synthetic_clicks.load(Ordering::Relaxed)
    }

    pub fn last_cancel_timestamp_ms(&self) -> Option<u64> {
        let v = self.last_cancel_ms_plus_one.load(Ordering::Acquire);
        if v == 0 {
            None
        } else {
            Some(v - 1)
        }
    }

    pub fn last_synthetic_mouse_ms(&self) -> Option<u64> {
        let v = self.last_synth_mouse_plus_one.load(Ordering::Acquire);
        if v == 0 {
            None
        } else {
            Some(v - 1)
        }
    }

    pub fn last_physical_down(&self) -> Option<(i32, i32, u64)> {
        self.phys_down.load()
    }

    pub fn last_physical_up(&self) -> Option<(i32, i32, u64)> {
        self.phys_up.load()
    }

    /// Clear `cancel` and transient state ONLY when starting a brand-new task.
    pub fn start_new_task(&self, drive_mode: bool) {
        self.paused.store(false, Ordering::Release);
        self.approval_active.store(false, Ordering::Release);
        self.approval_esc_declined.store(false, Ordering::Release);
        self.last_esc_plus_one.store(0, Ordering::Release);
        self.last_cancel_ms_plus_one.store(0, Ordering::Release);
        self.drive_anchor_set.store(false, Ordering::Release);
        self.drive_anchor_point.store(0, Ordering::Release);
        self.drive_active.store(drive_mode, Ordering::Release);
        self.cancel.store(false, Ordering::SeqCst);
    }

    /// Mark the active task as finished without clearing `cancel` (cleared only on next start).
    pub fn finish_task(&self) {
        self.drive_active.store(false, Ordering::Release);
        self.drive_anchor_set.store(false, Ordering::Release);
        self.paused.store(false, Ordering::Release);
        self.approval_active.store(false, Ordering::Release);
        self.approval_esc_declined.store(false, Ordering::Release);
    }

    /// Set whether an approval card is currently visible and awaiting a decision.
    pub fn set_approval_active(&self, active: bool) {
        if active {
            self.approval_esc_declined.store(false, Ordering::Release);
        }
        self.approval_active.store(active, Ordering::Release);
    }

    /// Trigger cancellation from the on-screen Stop button or rebindable hotkey.
    pub fn request_cancel(&self, now_ms: u64) {
        self.last_cancel_ms_plus_one
            .store(now_ms.saturating_add(1), Ordering::Release);
        self.cancel.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::Release);
    }

    /// Resume a paused `Drive` task after user takeover.
    pub fn resume(&self) {
        self.drive_anchor_set.store(false, Ordering::Release);
        self.paused.store(false, Ordering::Release);
    }

    /// Configure an optional rebindable stop hotkey virtual-key code (`0` disables).
    pub fn set_stop_vk_code(&self, vk_code: u32) {
        self.stop_vk_code.store(vk_code, Ordering::Release);
    }

    /// Handle a keyboard event from `WH_KEYBOARD_LL`. Lock-free and non-blocking.
    #[inline]
    pub fn on_key_event(&self, vk_code: u32, is_down: bool, is_physical: bool, now_ms: u64) {
        if !is_physical || !is_down {
            return;
        }

        if vk_code == VK_ESCAPE_CODE {
            if self.approval_active.load(Ordering::Acquire) {
                self.approval_esc_declined.store(true, Ordering::Release);
            }
            let prev = self
                .last_esc_plus_one
                .swap(now_ms.saturating_add(1), Ordering::AcqRel);
            if prev != 0 {
                let delta = now_ms.saturating_sub(prev - 1);
                if delta <= DOUBLE_ESC_WINDOW_MS {
                    self.last_esc_plus_one.store(0, Ordering::Release);
                    self.request_cancel(now_ms);
                }
            }
            return;
        }

        let stop_vk = self.stop_vk_code.load(Ordering::Acquire);
        if stop_vk != 0 && vk_code == stop_vk {
            self.request_cancel(now_ms);
            return;
        }

        if self.drive_active.load(Ordering::Acquire)
            && !self.approval_active.load(Ordering::Acquire)
        {
            self.paused.store(true, Ordering::Release);
        }
    }

    /// Handle a mouse event from `WH_MOUSE_LL`. Lock-free and non-blocking.
    #[inline]
    pub fn on_mouse_event(
        &self,
        kind: MouseEventKind,
        x: i32,
        y: i32,
        is_physical: bool,
        now_ms: u64,
    ) {
        if !is_physical {
            if matches!(kind, MouseEventKind::LeftDown | MouseEventKind::LeftUp) {
                self.last_synth_mouse_plus_one
                    .store(now_ms.saturating_add(1), Ordering::Release);
            }
            return;
        }

        match kind {
            MouseEventKind::LeftDown => self.phys_down.store(x, y, now_ms),
            MouseEventKind::LeftUp => self.phys_up.store(x, y, now_ms),
            MouseEventKind::Move | MouseEventKind::Other => {}
        }

        if self.drive_active.load(Ordering::Acquire)
            && !self.approval_active.load(Ordering::Acquire)
        {
            match kind {
                // Physical button-down or wheel immediately pauses Drive.
                MouseEventKind::LeftDown | MouseEventKind::Other => {
                    self.paused.store(true, Ordering::Release);
                }
                // Ignore trailing button-up so releasing a click used to start Drive doesn't pause.
                MouseEventKind::LeftUp => {}
                // Ignore tiny optical jitter under `MOUSE_PAUSE_DEADZONE_PX` from start/resume anchor.
                MouseEventKind::Move => {
                    if !self.drive_anchor_set.load(Ordering::Acquire) {
                        self.drive_anchor_point
                            .store(pack_point(x, y), Ordering::Release);
                        self.drive_anchor_set.store(true, Ordering::Release);
                    } else {
                        let (ax, ay) =
                            unpack_point(self.drive_anchor_point.load(Ordering::Acquire));
                        let dx = x.saturating_sub(ax).saturating_abs();
                        let dy = y.saturating_sub(ay).saturating_abs();
                        if dx >= MOUSE_PAUSE_DEADZONE_PX || dy >= MOUSE_PAUSE_DEADZONE_PX {
                            self.paused.store(true, Ordering::Release);
                        }
                    }
                }
            }
        }
    }

    /// Verify that an approval submission corresponds to a fresh, unconsumed, real
    /// physical mouse click inside `bounds` (with no newer synthetic mouse click).
    pub fn verify_physical_click(
        &self,
        bounds: &Rect,
        now_ms: u64,
        window_ms: u64,
    ) -> PhysicalClickVerdict {
        let up = self.phys_up.load();
        let down = self.phys_down.load();

        // Prefer the latest physical mouse-up; fall back to mouse-down if click fired first.
        let candidate = match (up, down) {
            (Some(u), Some(d)) => {
                if u.2 >= d.2 {
                    Some(u)
                } else {
                    Some(d)
                }
            }
            (Some(u), None) => Some(u),
            (None, Some(d)) => Some(d),
            (None, None) => None,
        };

        let Some((x, y, click_ms)) = candidate else {
            self.rejected_synthetic_clicks
                .fetch_add(1, Ordering::Relaxed);
            return PhysicalClickVerdict::NoPhysicalClick;
        };

        let consumed = self.last_consumed_click_plus_one.load(Ordering::Acquire);
        if consumed != 0 && click_ms < consumed {
            self.rejected_synthetic_clicks
                .fetch_add(1, Ordering::Relaxed);
            return PhysicalClickVerdict::AlreadyConsumed;
        }

        let last_synth = self.last_synth_mouse_plus_one.load(Ordering::Acquire);
        if last_synth != 0 && (last_synth - 1) >= click_ms {
            self.rejected_synthetic_clicks
                .fetch_add(1, Ordering::Relaxed);
            return PhysicalClickVerdict::SyntheticMoreRecent;
        }

        let age_ms = now_ms.saturating_sub(click_ms);
        if age_ms > window_ms {
            self.rejected_synthetic_clicks
                .fetch_add(1, Ordering::Relaxed);
            return PhysicalClickVerdict::Stale { age_ms };
        }

        if !rect_contains(bounds, x, y) {
            self.rejected_synthetic_clicks
                .fetch_add(1, Ordering::Relaxed);
            return PhysicalClickVerdict::OutsideBounds { x, y };
        }

        // Atomically consume this physical click timestamp so concurrent calls cannot
        // both authorize on the same physical mouse event.
        let target = click_ms.saturating_add(1);
        loop {
            let current = self.last_consumed_click_plus_one.load(Ordering::Acquire);
            if current != 0 && click_ms < current {
                self.rejected_synthetic_clicks
                    .fetch_add(1, Ordering::Relaxed);
                return PhysicalClickVerdict::AlreadyConsumed;
            }
            if self
                .last_consumed_click_plus_one
                .compare_exchange_weak(current, target, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return PhysicalClickVerdict::Accepted { x, y, age_ms };
            }
        }
    }
}

/// Process-wide singleton `SafetyState` accessible from Win32 hook callbacks without locks.
pub fn global_safety() -> &'static SafetyState {
    static STATE: OnceLock<SafetyState> = OnceLock::new();
    STATE.get_or_init(SafetyState::new)
}

/// Monotonic millisecond clock matching Windows `GetTickCount64` on Windows targets.
pub fn monotonic_ms() -> u64 {
    #[cfg(windows)]
    {
        crate::hooks::tick_ms()
    }
    #[cfg(not(windows))]
    {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        START
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB_INJECTED: u32 = 16;
    const KB_LOWER_IL: u32 = 2;
    const MS_INJECTED: u32 = 1;
    const MS_LOWER_IL: u32 = 2;

    #[test]
    fn double_esc_triggers_within_500ms_and_ignores_slow_or_injected() {
        let s = SafetyState::new();
        s.start_new_task(false);

        // Injected Esc never counts.
        s.on_key_event(VK_ESCAPE_CODE, true, false, 100);
        s.on_key_event(VK_ESCAPE_CODE, true, false, 200);
        assert!(!s.is_cancelled());

        // Single physical Esc does not kill the task.
        s.on_key_event(VK_ESCAPE_CODE, true, true, 1_000);
        assert!(!s.is_cancelled());

        // Second physical Esc > 500 ms later does not trigger kill switch.
        s.on_key_event(VK_ESCAPE_CODE, true, true, 1_501);
        assert!(!s.is_cancelled());

        // Physical Esc <= 500 ms after the previous one triggers kill switch immediately.
        s.on_key_event(VK_ESCAPE_CODE, true, true, 2_001);
        assert!(s.is_cancelled());
        assert_eq!(s.last_cancel_timestamp_ms(), Some(2_001));

        // Cancel stays sticky until a new task starts.
        assert!(s.is_cancelled());
        s.start_new_task(false);
        assert!(!s.is_cancelled());
    }

    #[test]
    fn double_esc_works_at_timestamp_zero() {
        let s = SafetyState::new();
        s.start_new_task(false);
        s.on_key_event(VK_ESCAPE_CODE, true, true, 0);
        assert!(!s.is_cancelled());
        s.on_key_event(VK_ESCAPE_CODE, true, true, 500);
        assert!(s.is_cancelled());
    }

    #[test]
    fn drive_mode_pauses_on_physical_input_only() {
        let s = SafetyState::new();
        s.start_new_task(true);

        // Injected input does not pause Drive.
        s.on_key_event(0x41, true, false, 100);
        s.on_mouse_event(MouseEventKind::LeftDown, 50, 50, false, 110);
        assert!(!s.is_paused());

        // Physical key pauses Drive; resume clears it.
        s.on_key_event(0x41, true, true, 200);
        assert!(s.is_paused());
        s.resume();
        assert!(!s.is_paused());

        // Physical mouse move below 8 px deadzone does NOT pause Drive; >= 8 px pauses.
        s.on_mouse_event(MouseEventKind::Move, 120, 140, true, 300); // sets anchor
        assert!(!s.is_paused());
        s.on_mouse_event(MouseEventKind::Move, 125, 144, true, 310); // 5px/4px jitter
        assert!(!s.is_paused());
        s.on_mouse_event(MouseEventKind::Move, 128, 140, true, 320); // 8px move
        assert!(s.is_paused());
        s.resume();
        assert!(!s.is_paused());

        // During an approval card prompt, physical mouse interaction does not spuriously pause.
        s.set_approval_active(true);
        s.on_mouse_event(MouseEventKind::LeftDown, 200, 200, true, 400);
        assert!(!s.is_paused());
    }

    #[test]
    fn escape_and_key_up_never_pause_drive_mode() {
        let s = SafetyState::new();
        s.start_new_task(true);

        // Trailing Enter key-up (WM_KEYUP / WM_SYSKEYUP) must never pause Drive.
        s.on_key_event(0x0D, false, true, 100);
        assert!(!s.is_paused());
        assert!(!s.is_cancelled());

        // Single physical Esc must never pause Drive (so second Esc can arrive cleanly).
        s.on_key_event(VK_ESCAPE_CODE, true, true, 200);
        assert!(!s.is_paused());
        assert!(!s.is_cancelled());
        s.on_key_event(VK_ESCAPE_CODE, false, true, 250);
        assert!(!s.is_paused());
        assert!(!s.is_cancelled());

        // Second physical Esc <= 500 ms kills the task without setting paused.
        s.on_key_event(VK_ESCAPE_CODE, true, true, 450);
        assert!(s.is_cancelled());
        assert!(!s.is_paused());
    }

    #[test]
    fn rebindable_stop_hotkey_cancels_task() {
        let s = SafetyState::new();
        s.start_new_task(true);
        s.set_stop_vk_code(0x7B); // F12
        s.on_key_event(0x7B, true, false, 100); // synthetic ignored
        assert!(!s.is_cancelled());
        s.on_key_event(0x7B, true, true, 120);
        assert!(s.is_cancelled());
    }

    #[test]
    fn physical_flag_helpers_reject_injected_and_ovr1d3_tag() {
        assert!(is_physical_keyboard_event(0, KB_INJECTED, KB_LOWER_IL, 0));
        assert!(!is_physical_keyboard_event(
            KB_INJECTED,
            KB_INJECTED,
            KB_LOWER_IL,
            0
        ));
        assert!(!is_physical_keyboard_event(
            KB_LOWER_IL,
            KB_INJECTED,
            KB_LOWER_IL,
            0
        ));
        assert!(!is_physical_keyboard_event(
            0,
            KB_INJECTED,
            KB_LOWER_IL,
            OVR1D3_EXTRA_INFO
        ));

        assert!(is_physical_mouse_event(0, MS_INJECTED, MS_LOWER_IL, 0));
        assert!(!is_physical_mouse_event(
            MS_INJECTED,
            MS_INJECTED,
            MS_LOWER_IL,
            0
        ));
        assert!(!is_physical_mouse_event(
            MS_LOWER_IL,
            MS_INJECTED,
            MS_LOWER_IL,
            0
        ));
        assert!(!is_physical_mouse_event(
            0,
            MS_INJECTED,
            MS_LOWER_IL,
            OVR1D3_EXTRA_INFO
        ));
    }

    #[test]
    fn approval_gate_accepts_only_fresh_unconsumed_physical_click_inside_bounds() {
        let s = SafetyState::new();
        let bounds = Rect {
            x: 100,
            y: 200,
            w: 420,
            h: 220,
        };

        // No physical click recorded.
        assert_eq!(
            s.verify_physical_click(&bounds, 1_000, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::NoPhysicalClick
        );

        // Synthetic click inside bounds is rejected.
        s.on_mouse_event(MouseEventKind::LeftDown, 250, 350, false, 1_100);
        s.on_mouse_event(MouseEventKind::LeftUp, 250, 350, false, 1_110);
        assert_eq!(
            s.verify_physical_click(&bounds, 1_120, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::NoPhysicalClick
        );

        // Physical click outside bounds is rejected.
        s.on_mouse_event(MouseEventKind::LeftUp, 50, 50, true, 1_200);
        assert_eq!(
            s.verify_physical_click(&bounds, 1_250, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::OutsideBounds { x: 50, y: 50 }
        );

        // Stale physical click inside bounds is rejected.
        s.on_mouse_event(MouseEventKind::LeftUp, 250, 350, true, 2_000);
        assert_eq!(
            s.verify_physical_click(&bounds, 2_600, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::Stale { age_ms: 600 }
        );

        // Synthetic click more recent than a fresh physical click is rejected.
        s.on_mouse_event(MouseEventKind::LeftUp, 250, 350, true, 3_000);
        s.on_mouse_event(MouseEventKind::LeftUp, 250, 350, false, 3_050);
        assert_eq!(
            s.verify_physical_click(&bounds, 3_100, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::SyntheticMoreRecent
        );

        // Synthetic click at the exact same millisecond as a physical click is rejected.
        s.on_mouse_event(MouseEventKind::LeftUp, 250, 350, true, 3_500);
        s.on_mouse_event(MouseEventKind::LeftUp, 250, 350, false, 3_500);
        assert_eq!(
            s.verify_physical_click(&bounds, 3_520, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::SyntheticMoreRecent
        );

        // Fresh physical click inside bounds passes once, then is marked consumed.
        s.on_mouse_event(MouseEventKind::LeftUp, 300, 380, true, 4_000);
        assert_eq!(
            s.verify_physical_click(&bounds, 4_120, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::Accepted {
                x: 300,
                y: 380,
                age_ms: 120
            }
        );
        assert_eq!(
            s.verify_physical_click(&bounds, 4_150, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::AlreadyConsumed
        );
        assert!(s.rejected_synthetic_clicks() >= 6);
        assert_eq!(APPROVAL_TIMEOUT_SECS, 60);
    }

    #[test]
    fn single_esc_declines_active_approval_without_killing_task() {
        let s = SafetyState::new();
        s.start_new_task(false);
        s.set_approval_active(true);

        // Synthetic Esc must not decline approval.
        s.on_key_event(VK_ESCAPE_CODE, true, false, 100);
        assert!(!s.take_approval_esc_declined());

        // Single physical Esc declines approval but does not trigger double-Esc kill switch.
        s.on_key_event(VK_ESCAPE_CODE, true, true, 200);
        assert!(s.take_approval_esc_declined());
        assert!(!s.take_approval_esc_declined());
        assert!(!s.is_cancelled());
    }
}

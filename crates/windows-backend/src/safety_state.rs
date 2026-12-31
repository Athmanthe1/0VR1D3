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
/// Win32 virtual-key code used by IME / Unicode packet injection (`VK_PACKET`).
pub const VK_PACKET_CODE: u32 = 0xE7;
/// Maximum interval between two physical `Esc` presses to trigger the kill switch.
pub const DOUBLE_ESC_WINDOW_MS: u64 = 500;
/// Maximum age of a physical mouse click accepted by the approval gate.
pub const PHYSICAL_CLICK_WINDOW_MS: u64 = 500;
/// Auto-decline timeout for the approval card (enforced in Rust).
pub const APPROVAL_TIMEOUT_SECS: u64 = 60;
/// Cumulative physical mouse movement threshold (pixels) required within
/// [`MOUSE_MOVE_WINDOW_MS`] to pause `Drive` mode (filters OS/touchpad jitter).
pub const MOUSE_MOVE_PAUSE_THRESHOLD_PX: i32 = 36;
/// Sliding time window (ms) for accumulating physical mouse movement distance.
pub const MOUSE_MOVE_WINDOW_MS: u64 = 300;
/// Grace window (ms) after normal `SendInput` click/move completes during which OS-synthesized
/// `WM_MOUSEMOVE` events re-anchor without pausing.
pub const MOUSE_MOVE_GRACE_MS: u64 = 350;
/// Grace window (ms) after post-approval or post-resume handoff before physical mouse moves pause Drive.
pub const HANDOFF_MOUSE_GRACE_MS: u64 = 400;
/// Extended grace window (ms) after `open_app`, `open_url`, or `focus_window` so browser/app
/// activation cursor warps (e.g., `dx=-41`) never falsely pause `Drive`.
/// Physical `Esc x2`, button clicks, wheel events, and key presses stay live immediately.
pub const POST_LAUNCH_MOUSE_GRACE_MS: u64 = 1_000;
/// Kept as an alias matching the updated cumulative threshold for external callers.
pub const MOUSE_PAUSE_DEADZONE_PX: i32 = MOUSE_MOVE_PAUSE_THRESHOLD_PX;

/// Win32 message IDs recorded in diagnostic pause reasons.
pub const WM_LBUTTONDOWN_CODE: u32 = 0x0201;
pub const WM_RBUTTONDOWN_CODE: u32 = 0x0204;
pub const WM_MBUTTONDOWN_CODE: u32 = 0x0207;
pub const WM_MOUSEWHEEL_CODE: u32 = 0x020A;
pub const WM_MOUSEHWHEEL_CODE: u32 = 0x020E;

const PAUSE_REASON_NONE: u32 = 0;
const PAUSE_REASON_MOUSE_MOVE: u32 = 1;
const PAUSE_REASON_MOUSE_BTN: u32 = 2;
const PAUSE_REASON_KEY: u32 = 3;

/// Normalized mouse event kind passed from `WH_MOUSE_LL` into `SafetyState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventKind {
    LeftDown,
    LeftUp,
    RightDown,
    MiddleDown,
    Wheel,
    HWheel,
    Move,
    Other,
}

impl MouseEventKind {
    #[inline]
    fn msg_code(self) -> u32 {
        match self {
            MouseEventKind::LeftDown => WM_LBUTTONDOWN_CODE,
            MouseEventKind::RightDown => WM_RBUTTONDOWN_CODE,
            MouseEventKind::MiddleDown => WM_MBUTTONDOWN_CODE,
            MouseEventKind::Wheel => WM_MOUSEWHEEL_CODE,
            MouseEventKind::HWheel => WM_MOUSEHWHEEL_CODE,
            _ => 0,
        }
    }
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

#[inline]
fn step_distance_px(dx: i32, dy: i32) -> u64 {
    let x = dx as i64;
    let y = dy as i64;
    let sq = x.saturating_mul(x).saturating_add(y.saturating_mul(y)) as u64;
    sq.isqrt()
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
    last_mouse_set: AtomicBool,
    last_mouse_point: AtomicU64,
    move_window_start_plus_one: AtomicU64,
    move_window_accum_px: AtomicU64,
    move_grace_until_plus_one: AtomicU64,
    reanchor_on_grace_exit: AtomicBool,
    pause_reason_kind: AtomicU32,
    pause_reason_a: AtomicU64,
    pause_reason_b: AtomicU64,
    pause_reason_c: AtomicU64,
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
            last_mouse_set: AtomicBool::new(false),
            last_mouse_point: AtomicU64::new(0),
            move_window_start_plus_one: AtomicU64::new(0),
            move_window_accum_px: AtomicU64::new(0),
            move_grace_until_plus_one: AtomicU64::new(0),
            reanchor_on_grace_exit: AtomicBool::new(false),
            pause_reason_kind: AtomicU32::new(PAUSE_REASON_NONE),
            pause_reason_a: AtomicU64::new(0),
            pause_reason_b: AtomicU64::new(0),
            pause_reason_c: AtomicU64::new(0),
            phys_down: AtomicMouseSample::new(),
            phys_up: AtomicMouseSample::new(),
        }
    }

    #[inline]
    fn reset_move_tracking(&self, cursor: Option<(i32, i32)>) {
        self.move_window_start_plus_one.store(0, Ordering::Release);
        self.move_window_accum_px.store(0, Ordering::Release);
        if let Some((x, y)) = cursor {
            let packed = pack_point(x, y);
            self.drive_anchor_point.store(packed, Ordering::Release);
            self.drive_anchor_set.store(true, Ordering::Release);
            self.last_mouse_point.store(packed, Ordering::Release);
            self.last_mouse_set.store(true, Ordering::Release);
        } else {
            self.drive_anchor_set.store(false, Ordering::Release);
            self.last_mouse_set.store(false, Ordering::Release);
        }
    }

    #[inline]
    fn clear_pause_reason(&self) {
        self.pause_reason_kind
            .store(PAUSE_REASON_NONE, Ordering::Release);
        self.pause_reason_a.store(0, Ordering::Release);
        self.pause_reason_b.store(0, Ordering::Release);
        self.pause_reason_c.store(0, Ordering::Release);
    }

    #[inline]
    fn trigger_pause(&self, kind: u32, a: u64, b: u64, c: u64) {
        if !self.paused.swap(true, Ordering::AcqRel) {
            self.pause_reason_a.store(a, Ordering::Release);
            self.pause_reason_b.store(b, Ordering::Release);
            self.pause_reason_c.store(c, Ordering::Release);
            self.pause_reason_kind.store(kind, Ordering::Release);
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

    /// Return the human-readable trigger for the current pause state (never called on hook thread).
    pub fn pause_reason_string(&self) -> String {
        let kind = self.pause_reason_kind.load(Ordering::Acquire);
        let a = self.pause_reason_a.load(Ordering::Acquire);
        let b = self.pause_reason_b.load(Ordering::Acquire);
        let c = self.pause_reason_c.load(Ordering::Acquire);
        match kind {
            PAUSE_REASON_MOUSE_MOVE => {
                let dx = a as u32 as i32;
                let dy = b as u32 as i32;
                format!("mouse_move dx={dx} dy={dy} cum={c}px")
            }
            PAUSE_REASON_MOUSE_BTN => format!("mouse_btn msg=0x{a:x}"),
            PAUSE_REASON_KEY => format!("key vk=0x{a:x}"),
            _ => "unknown".into(),
        }
    }

    pub fn current_anchor(&self) -> Option<(i32, i32)> {
        if self.drive_anchor_set.load(Ordering::Acquire) {
            Some(unpack_point(
                self.drive_anchor_point.load(Ordering::Acquire),
            ))
        } else {
            None
        }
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

    /// Arm a new task using an explicit cursor anchor (testable cross-platform).
    pub fn start_new_task_with_cursor(&self, drive_mode: bool, cursor: Option<(i32, i32)>) {
        self.paused.store(false, Ordering::Release);
        self.clear_pause_reason();
        self.approval_active.store(false, Ordering::Release);
        self.approval_esc_declined.store(false, Ordering::Release);
        self.last_esc_plus_one.store(0, Ordering::Release);
        self.last_cancel_ms_plus_one.store(0, Ordering::Release);
        self.move_grace_until_plus_one.store(0, Ordering::Release);
        self.reanchor_on_grace_exit.store(false, Ordering::Release);
        self.reset_move_tracking(if drive_mode { cursor } else { None });
        self.drive_active.store(drive_mode, Ordering::Release);
        self.cancel.store(false, Ordering::SeqCst);
    }

    /// Clear `cancel` and transient state ONLY when starting a brand-new task.
    /// In `Drive` mode on Windows, initializes the mouse anchor from `GetCursorPos()`
    /// (never `(0, 0)`).
    pub fn start_new_task(&self, drive_mode: bool) {
        let cursor = if drive_mode {
            platform_cursor_pos()
        } else {
            None
        };
        self.start_new_task_with_cursor(drive_mode, cursor);
    }

    /// Mark the active task as finished without clearing `cancel` (cleared only on next start).
    pub fn finish_task(&self) {
        self.drive_active.store(false, Ordering::Release);
        self.move_grace_until_plus_one.store(0, Ordering::Release);
        self.reanchor_on_grace_exit.store(false, Ordering::Release);
        self.reset_move_tracking(None);
        self.paused.store(false, Ordering::Release);
        self.clear_pause_reason();
        self.approval_active.store(false, Ordering::Release);
        self.approval_esc_declined.store(false, Ordering::Release);
    }

    /// Set whether Drive-mode takeover detection is armed.
    ///
    /// While `false` (e.g., during 0VR1D3's own Approval Card or Ask User modal),
    /// physical mouse clicks are still recorded for approval verification, but
    /// movement/clicks/keys never trip `paused = true`.
    pub fn set_drive_active(&self, active: bool) {
        self.drive_active.store(active, Ordering::Release);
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

    /// Resume a paused `Drive` task with an explicit cursor anchor (testable cross-platform).
    pub fn resume_with_cursor(&self, cursor: Option<(i32, i32)>, now_ms: u64) {
        self.clear_pause_reason();
        self.reset_move_tracking(cursor);
        self.move_grace_until_plus_one.store(
            now_ms.saturating_add(MOUSE_MOVE_GRACE_MS).saturating_add(1),
            Ordering::Release,
        );
        self.paused.store(false, Ordering::Release);
    }

    /// Resume a paused `Drive` task after user takeover, syncing anchor from `GetCursorPos()`.
    pub fn resume(&self) {
        self.resume_with_cursor(platform_cursor_pos(), monotonic_ms());
    }

    /// Clean post-approval / post-resume handoff (testable cross-platform):
    /// re-anchor cursor, clear `paused = false`, start a 400 ms mouse-move grace window,
    /// and ONLY THEN re-arm `drive_active` (if `arm_drive` is true).
    pub fn resume_for_handoff_with_cursor(
        &self,
        arm_drive: bool,
        cursor: Option<(i32, i32)>,
        now_ms: u64,
    ) {
        self.clear_pause_reason();
        self.reset_move_tracking(cursor);
        self.reanchor_on_grace_exit.store(false, Ordering::Release);
        self.move_grace_until_plus_one.store(
            now_ms
                .saturating_add(HANDOFF_MOUSE_GRACE_MS)
                .saturating_add(1),
            Ordering::Release,
        );
        self.paused.store(false, Ordering::Release);
        self.drive_active.store(arm_drive, Ordering::Release);
    }

    /// Platform convenience wrapper reading `GetCursorPos()` and `monotonic_ms()`.
    pub fn resume_for_handoff(&self, arm_drive: bool) {
        self.resume_for_handoff_with_cursor(arm_drive, platform_cursor_pos(), monotonic_ms());
    }

    /// Sync the mouse anchor and apply a 350 ms `WM_MOUSEMOVE` grace window after
    /// a `SendInput` click/move completes.
    /// Physical `Esc x2`, mouse clicks, wheel events, and key presses stay active immediately.
    pub fn mark_mouse_grace_at(&self, now_ms: u64, cursor: Option<(i32, i32)>) {
        self.reset_move_tracking(cursor);
        self.reanchor_on_grace_exit.store(false, Ordering::Release);
        self.move_grace_until_plus_one.store(
            now_ms.saturating_add(MOUSE_MOVE_GRACE_MS).saturating_add(1),
            Ordering::Release,
        );
    }

    /// Platform convenience wrapper reading `GetCursorPos()` and `monotonic_ms()`.
    pub fn mark_mouse_grace(&self) {
        self.mark_mouse_grace_at(monotonic_ms(), platform_cursor_pos());
    }

    /// Extended 1,000 ms `WM_MOUSEMOVE` grace window after `open_app`, `open_url`, or
    /// `focus_window`, re-anchoring `(anchor_x, anchor_y)` when the grace window exits.
    /// Physical `Esc x2`, mouse clicks, wheel events, and key presses stay active immediately.
    pub fn mark_launch_mouse_grace_at(&self, now_ms: u64, cursor: Option<(i32, i32)>) {
        self.reset_move_tracking(cursor);
        self.reanchor_on_grace_exit.store(true, Ordering::Release);
        self.move_grace_until_plus_one.store(
            now_ms
                .saturating_add(POST_LAUNCH_MOUSE_GRACE_MS)
                .saturating_add(1),
            Ordering::Release,
        );
    }

    /// Platform convenience wrapper reading `GetCursorPos()` and `monotonic_ms()`.
    pub fn mark_launch_mouse_grace(&self) {
        self.mark_launch_mouse_grace_at(monotonic_ms(), platform_cursor_pos());
    }

    /// Re-anchor the mouse tracking origin from `GetCursorPos()` (e.g. after grace exit).
    pub fn reanchor_cursor(&self) {
        if let Some(pos) = platform_cursor_pos() {
            self.reset_move_tracking(Some(pos));
            self.reanchor_on_grace_exit.store(false, Ordering::Release);
        }
    }

    /// Configure an optional rebindable stop hotkey virtual-key code (`0` disables).
    pub fn set_stop_vk_code(&self, vk_code: u32) {
        self.stop_vk_code.store(vk_code, Ordering::Release);
    }

    /// Handle a keyboard event from `WH_KEYBOARD_LL`. Lock-free and non-blocking.
    #[inline]
    pub fn on_key_event(&self, vk_code: u32, is_down: bool, is_physical: bool, now_ms: u64) {
        if !is_physical || !is_down || vk_code == VK_PACKET_CODE {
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
            self.trigger_pause(PAUSE_REASON_KEY, vk_code as u64, 0, 0);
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
            // Keep anchor and last cursor synced to injected positions so the next
            // non-injected OS WM_MOUSEMOVE never sees a fake jump back to the old anchor.
            if matches!(
                kind,
                MouseEventKind::Move | MouseEventKind::LeftDown | MouseEventKind::LeftUp
            ) {
                self.reset_move_tracking(Some((x, y)));
            }
            return;
        }

        match kind {
            MouseEventKind::LeftDown => self.phys_down.store(x, y, now_ms),
            MouseEventKind::LeftUp => self.phys_up.store(x, y, now_ms),
            MouseEventKind::RightDown
            | MouseEventKind::MiddleDown
            | MouseEventKind::Wheel
            | MouseEventKind::HWheel
            | MouseEventKind::Move
            | MouseEventKind::Other => {}
        }

        if self.drive_active.load(Ordering::Acquire)
            && !self.approval_active.load(Ordering::Acquire)
        {
            match kind {
                // Physical button-down or wheel immediately pauses Drive (even during grace window).
                MouseEventKind::LeftDown
                | MouseEventKind::RightDown
                | MouseEventKind::MiddleDown
                | MouseEventKind::Wheel
                | MouseEventKind::HWheel
                | MouseEventKind::Other => {
                    self.trigger_pause(PAUSE_REASON_MOUSE_BTN, kind.msg_code() as u64, 0, 0);
                }
                // Ignore trailing button-up so releasing a click used to start Drive doesn't pause.
                MouseEventKind::LeftUp => {}
                MouseEventKind::Move => {
                    // First move without a pre-seeded anchor simply initializes the anchor.
                    if !self.last_mouse_set.load(Ordering::Acquire)
                        || !self.drive_anchor_set.load(Ordering::Acquire)
                    {
                        self.reset_move_tracking(Some((x, y)));
                        return;
                    }

                    let (lx, ly) = unpack_point(self.last_mouse_point.load(Ordering::Acquire));
                    // Ignore zero-delta WM_MOUSEMOVE events emitted by Windows on window
                    // activation / cursor shape changes without LLMHF_INJECTED.
                    if x == lx && y == ly {
                        return;
                    }

                    let grace_until = self.move_grace_until_plus_one.load(Ordering::Acquire);
                    if grace_until != 0 && now_ms < grace_until - 1 {
                        // During post-action grace window, re-anchor without pausing.
                        self.reset_move_tracking(Some((x, y)));
                        return;
                    }
                    // After a post-launch/focus grace window ends, re-anchor once on the first
                    // cursor sample so pre-grace cursor warps never compute a fake jump delta.
                    if self.reanchor_on_grace_exit.swap(false, Ordering::AcqRel) {
                        self.reset_move_tracking(Some((x, y)));
                        return;
                    }

                    self.last_mouse_point
                        .store(pack_point(x, y), Ordering::Release);

                    let dx = x.saturating_sub(lx);
                    let dy = y.saturating_sub(ly);
                    let step = step_distance_px(dx, dy);

                    let win_start_p1 = self.move_window_start_plus_one.load(Ordering::Acquire);
                    let accum = if win_start_p1 == 0
                        || now_ms.saturating_sub(win_start_p1 - 1) > MOUSE_MOVE_WINDOW_MS
                    {
                        self.move_window_start_plus_one
                            .store(now_ms.saturating_add(1), Ordering::Release);
                        self.drive_anchor_point
                            .store(pack_point(lx, ly), Ordering::Release);
                        step
                    } else {
                        self.move_window_accum_px
                            .load(Ordering::Acquire)
                            .saturating_add(step)
                    };
                    self.move_window_accum_px.store(accum, Ordering::Release);

                    if accum > MOUSE_MOVE_PAUSE_THRESHOLD_PX as u64 {
                        let (ax, ay) =
                            unpack_point(self.drive_anchor_point.load(Ordering::Acquire));
                        let total_dx = x.saturating_sub(ax);
                        let total_dy = y.saturating_sub(ay);
                        self.trigger_pause(
                            PAUSE_REASON_MOUSE_MOVE,
                            total_dx as u32 as u64,
                            total_dy as u32 as u64,
                            accum,
                        );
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

#[inline]
fn platform_cursor_pos() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        crate::hooks::cursor_pos()
    }
    #[cfg(not(windows))]
    {
        None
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
    fn drive_mode_pauses_on_physical_input_only_and_logs_reason() {
        let s = SafetyState::new();
        s.start_new_task_with_cursor(true, Some((120, 140)));
        assert_eq!(s.current_anchor(), Some((120, 140)));

        // Injected input and VK_PACKET never pause Drive.
        s.on_key_event(0x41, true, false, 100);
        s.on_key_event(VK_PACKET_CODE, true, true, 105);
        s.on_mouse_event(MouseEventKind::LeftDown, 50, 50, false, 110);
        assert!(!s.is_paused());

        // Physical key pauses Drive with diagnostic reason; resume clears it.
        s.on_key_event(0x41, true, true, 200);
        assert!(s.is_paused());
        assert_eq!(s.pause_reason_string(), "key vk=0x41");
        s.resume_with_cursor(Some((120, 140)), 250);
        assert!(!s.is_paused());

        // After grace window expires, physical right-click immediately pauses.
        s.on_mouse_event(MouseEventKind::RightDown, 200, 200, true, 300);
        assert!(s.is_paused());
        assert_eq!(s.pause_reason_string(), "mouse_btn msg=0x204");
        s.resume_with_cursor(Some((120, 140)), 350);

        // During an approval card prompt, physical mouse interaction does not spuriously pause.
        s.set_approval_active(true);
        s.on_mouse_event(MouseEventKind::LeftDown, 200, 200, true, 400);
        assert!(!s.is_paused());
    }

    #[test]
    fn injected_move_updates_anchor_and_zero_delta_moves_are_ignored() {
        let s = SafetyState::new();
        s.start_new_task_with_cursor(true, Some((100, 100)));

        // Injected SendInput moves cursor across the screen to (900, 500).
        s.on_mouse_event(MouseEventKind::Move, 900, 500, false, 100);
        assert_eq!(s.current_anchor(), Some((900, 500)));
        assert!(!s.is_paused());

        // Next OS/window-activation WM_MOUSEMOVE at (900, 500) without LLMHF_INJECTED
        // must be ignored (zero delta) and must NOT measure 800px back to (100, 100).
        s.on_mouse_event(MouseEventKind::Move, 900, 500, true, 120);
        assert!(!s.is_paused());

        // Small jitter (< 36 px) stays unpaused.
        s.on_mouse_event(MouseEventKind::Move, 912, 500, true, 140);
        assert!(!s.is_paused());
    }

    #[test]
    fn sliding_window_36px_300ms_threshold_for_mouse_move() {
        let s = SafetyState::new();
        s.start_new_task_with_cursor(true, Some((500, 500)));

        // Exact 36 px within 300 ms does NOT pause (must exceed 36 px).
        s.on_mouse_event(MouseEventKind::Move, 518, 500, true, 100); // 18 px
        s.on_mouse_event(MouseEventKind::Move, 536, 500, true, 200); // +18 = 36 px
        assert!(!s.is_paused());

        // Idle > 300 ms resets the sliding window.
        s.on_mouse_event(MouseEventKind::Move, 556, 500, true, 501); // 20 px new window
        assert!(!s.is_paused());

        // Another 20 px within 300 ms -> cumulative 40 px > 36 px => PAUSED with reason!
        s.on_mouse_event(MouseEventKind::Move, 576, 500, true, 650);
        assert!(s.is_paused());
        assert_eq!(s.pause_reason_string(), "mouse_move dx=40 dy=0 cum=40px");
    }

    #[test]
    fn grace_window_ignores_os_moves_but_honors_clicks_keys_and_double_esc() {
        let s = SafetyState::new();
        s.start_new_task_with_cursor(true, Some((100, 100)));
        s.mark_mouse_grace_at(1_000, Some((100, 100)));

        // Big OS cursor jump inside 350 ms grace window only re-anchors.
        s.on_mouse_event(MouseEventKind::Move, 400, 400, true, 1_200);
        assert!(!s.is_paused());
        assert_eq!(s.current_anchor(), Some((400, 400)));

        // Physical mouse button click STILL pauses immediately during grace window!
        s.on_mouse_event(MouseEventKind::LeftDown, 400, 400, true, 1_250);
        assert!(s.is_paused());
        assert_eq!(s.pause_reason_string(), "mouse_btn msg=0x201");

        // Double Esc STILL cancels immediately during grace window!
        s.on_key_event(VK_ESCAPE_CODE, true, true, 1_260);
        s.on_key_event(VK_ESCAPE_CODE, true, true, 1_300);
        assert!(s.is_cancelled());

        // After 350 ms grace expires, > 36 px physical movement pauses again.
        s.start_new_task_with_cursor(true, Some((100, 100)));
        s.mark_mouse_grace_at(2_000, Some((100, 100)));
        s.on_mouse_event(MouseEventKind::Move, 160, 100, true, 2_350);
        assert!(s.is_paused());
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

    #[test]
    fn post_launch_grace_window_is_1000ms_and_reanchors_while_clicks_and_esc_stay_instant() {
        let s = SafetyState::new();
        s.start_new_task_with_cursor(true, Some((500, 500)));

        // Simulate open_url activating browser -> 1,000 ms grace window.
        s.mark_launch_mouse_grace_at(1_000, Some((500, 500)));

        // OS cursor warp dx=-41 during grace window MUST NOT pause Drive.
        s.on_mouse_event(MouseEventKind::Move, 459, 500, true, 1_400);
        assert!(!s.is_paused());
        s.on_mouse_event(MouseEventKind::Move, 400, 500, true, 1_999);
        assert!(!s.is_paused());

        // First move after grace window exits re-anchors cleanly without pausing (even if far away).
        s.on_mouse_event(MouseEventKind::Move, 200, 200, true, 2_050);
        assert!(!s.is_paused());

        // Subsequent real physical move > 36 px within 300 ms pauses immediately.
        s.on_mouse_event(MouseEventKind::Move, 260, 200, true, 2_100);
        assert!(s.is_paused());

        // Resume and verify physical click & Esc x2 ignore the 1,000 ms grace window completely.
        s.resume_with_cursor(Some((260, 200)), 2_200);
        s.mark_launch_mouse_grace_at(2_200, Some((260, 200)));
        s.on_mouse_event(MouseEventKind::LeftDown, 260, 200, true, 2_250);
        assert!(s.is_paused());

        s.resume_with_cursor(Some((260, 200)), 2_300);
        s.mark_launch_mouse_grace_at(2_300, Some((260, 200)));
        s.on_key_event(VK_ESCAPE_CODE, true, true, 2_320);
        s.on_key_event(VK_ESCAPE_CODE, true, true, 2_420);
        assert!(s.is_cancelled());
    }

    #[test]
    fn disarmed_drive_suppresses_pause_while_recording_physical_approval_clicks() {
        let s = SafetyState::new();
        let btn = Rect {
            x: 300,
            y: 400,
            w: 120,
            h: 40,
        };
        s.start_new_task_with_cursor(true, Some((100, 100)));
        // Disarm Drive before showing 0VR1D3's own Approval Card or Ask User modal.
        s.set_drive_active(false);
        assert!(!s.is_drive_active());

        // Physical mouse move, click, and typing while disarmed MUST NOT set paused = true.
        s.on_mouse_event(MouseEventKind::Move, 350, 420, true, 1_000);
        s.on_mouse_event(MouseEventKind::LeftDown, 350, 420, true, 1_020);
        s.on_mouse_event(MouseEventKind::LeftUp, 350, 420, true, 1_050);
        s.on_key_event(0x41, true, true, 1_060);
        assert!(!s.is_paused());

        // Physical click IS still recorded and accepted by the approval gate.
        assert_eq!(
            s.verify_physical_click(&btn, 1_100, PHYSICAL_CLICK_WINDOW_MS),
            PhysicalClickVerdict::Accepted {
                x: 350,
                y: 420,
                age_ms: 50
            }
        );

        // Post-approval handoff clears paused, re-anchors, applies 400 ms move grace, and re-arms Drive.
        s.resume_for_handoff_with_cursor(true, Some((350, 420)), 1_200);
        assert!(!s.is_paused());
        assert!(s.is_drive_active());
        assert_eq!(s.current_anchor(), Some((350, 420)));

        // Move inside 400 ms handoff grace window re-anchors without pausing.
        s.on_mouse_event(MouseEventKind::Move, 500, 500, true, 1_500);
        assert!(!s.is_paused());
        // Move after 400 ms grace expires pauses normally.
        s.on_mouse_event(MouseEventKind::Move, 600, 500, true, 1_650);
        assert!(s.is_paused());
    }
}

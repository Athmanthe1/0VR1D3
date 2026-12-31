//! Real virtual mouse and keyboard input via `SendInput` (Spec M5, `Drive` mode only).
//!
//! Safety guarantees:
//! - Every synthetic `INPUT` is tagged with `dwExtraInfo = OVR1D3_EXTRA_INFO` so our own
//!   `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hooks never mistake 0VR1D3's actions for human takeover.
//! - Every click, scroll, typing chunk, and key chord checks target foreground window,
//!   `cancel`, and `paused`.
//! - An RAII `Drop` guard (`InputGuard`) tracks every held key and mouse button and releases
//!   them in LIFO order on stop, pause, error, or panic (zero stuck keys).

use crate::input_math::{
    classify_char_input, interpolate_mouse_path, parse_key_chord, split_typing_chunks,
    CharInputPlan, HeldInputTracker, KeySpec, MouseButton, TextSegment, EDIT_CLEAR_SETTLE_MS,
    MODIFIER_WAIT_MAX_MS, MOUSE_MOVE_DURATION_MS, MOUSE_MOVE_STEPS, TYPING_CHUNK_CHARS,
    UNICODE_CHAR_PACING_MS, VK_CHAR_PACING_MS,
};
use crate::safety_state::{global_safety, OVR1D3_EXTRA_INFO};
use crate::uia_worker::virtual_desktop;
use exec_core::types::Direction;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, MapVirtualKeyExW, SendInput, VkKeyScanExW, INPUT, INPUT_0,
    INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
    VK_CONTROL, VK_LBUTTON, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MBUTTON, VK_MENU,
    VK_RBUTTON, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowThreadProcessId, WHEEL_DELTA,
};

const MODIFIER_VKS: &[VIRTUAL_KEY] = &[
    VK_CONTROL,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_MENU,
    VK_LMENU,
    VK_RMENU,
    VK_SHIFT,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LWIN,
    VK_RWIN,
];

fn make_mouse_input(
    dx: i32,
    dy: i32,
    mouse_data: u32,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OVR1D3_EXTRA_INFO,
            },
        },
    }
}

fn make_vk_input_with_scan(spec: KeySpec, scan: u16, key_up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if spec.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(spec.vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OVR1D3_EXTRA_INFO,
            },
        },
    }
}

fn make_vk_input(spec: KeySpec, key_up: bool) -> INPUT {
    make_vk_input_with_scan(spec, 0, key_up)
}

fn make_unicode_input(code_unit: u16, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: code_unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OVR1D3_EXTRA_INFO,
            },
        },
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        return Err(format!(
            "SendInput delivered {sent}/{} events (blocked by UIPI/admin window?)",
            inputs.len()
        ));
    }
    Ok(())
}

/// RAII guard guaranteeing every held key and mouse button is released cleanly on
/// scope exit, early return, cancel, pause, error, or panic.
pub struct InputGuard {
    tracker: HeldInputTracker,
}

impl Default for InputGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl InputGuard {
    pub fn new() -> Self {
        Self {
            tracker: HeldInputTracker::new(),
        }
    }

    pub fn key_down_with_scan(&mut self, spec: KeySpec, scan: u16) -> Result<(), String> {
        self.tracker.record_key_down(spec);
        let res = send_inputs(&[make_vk_input_with_scan(spec, scan, false)]);
        if res.is_err() {
            // Best-effort release if SendInput partially failed.
            let _ = unsafe {
                SendInput(
                    &[make_vk_input_with_scan(spec, scan, true)],
                    size_of::<INPUT>() as i32,
                )
            };
            self.tracker.record_key_up(spec);
        }
        res
    }

    pub fn key_up_with_scan(&mut self, spec: KeySpec, scan: u16) {
        let _ = unsafe {
            SendInput(
                &[make_vk_input_with_scan(spec, scan, true)],
                size_of::<INPUT>() as i32,
            )
        };
        self.tracker.record_key_up(spec);
    }

    pub fn key_down(&mut self, spec: KeySpec) -> Result<(), String> {
        self.key_down_with_scan(spec, 0)
    }

    pub fn key_up(&mut self, spec: KeySpec) {
        self.key_up_with_scan(spec, 0);
    }

    pub fn button_down(&mut self, btn: MouseButton) -> Result<(), String> {
        let flag = match btn {
            MouseButton::Left => MOUSEEVENTF_LEFTDOWN,
            MouseButton::Right => MOUSEEVENTF_RIGHTDOWN,
        };
        self.tracker.record_button_down(btn);
        let res = send_inputs(&[make_mouse_input(0, 0, 0, flag)]);
        if res.is_err() {
            let up_flag = match btn {
                MouseButton::Left => MOUSEEVENTF_LEFTUP,
                MouseButton::Right => MOUSEEVENTF_RIGHTUP,
            };
            let _ = unsafe {
                SendInput(
                    &[make_mouse_input(0, 0, 0, up_flag)],
                    size_of::<INPUT>() as i32,
                )
            };
            self.tracker.record_button_up(btn);
        }
        res
    }

    pub fn button_up(&mut self, btn: MouseButton) {
        let flag = match btn {
            MouseButton::Left => MOUSEEVENTF_LEFTUP,
            MouseButton::Right => MOUSEEVENTF_RIGHTUP,
        };
        let _ = unsafe {
            SendInput(
                &[make_mouse_input(0, 0, 0, flag)],
                size_of::<INPUT>() as i32,
            )
        };
        self.tracker.record_button_up(btn);
    }
}

impl Drop for InputGuard {
    fn drop(&mut self) {
        let (buttons, keys) = self.tracker.drain_release_order();
        for btn in buttons {
            let flag = match btn {
                MouseButton::Left => MOUSEEVENTF_LEFTUP,
                MouseButton::Right => MOUSEEVENTF_RIGHTUP,
            };
            let _ = unsafe {
                SendInput(
                    &[make_mouse_input(0, 0, 0, flag)],
                    size_of::<INPUT>() as i32,
                )
            };
        }
        for key in keys {
            let _ = unsafe { SendInput(&[make_vk_input(key, true)], size_of::<INPUT>() as i32) };
        }
    }
}

fn check_stop_or_pause(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("stopped by user".into());
    }
    if global_safety().is_paused() {
        return Err("paused by user input".into());
    }
    Ok(())
}

/// Ensure the foreground window matches `target_hwnd` (or a popup/dialog owned by the same PID).
/// If not already foreground, attempts `force_foreground(target_hwnd)` once (re-anchoring cursor
/// with the mouse grace window) before failing with `"target window is not in the foreground"`.
pub fn ensure_foreground_target(target_hwnd: isize) -> Result<(), String> {
    if target_hwnd == 0 {
        return Err("no target window locked".into());
    }
    if crate::uia_worker::is_foreground_matching_hwnd(target_hwnd) {
        return Ok(());
    }
    if crate::uia_worker::force_foreground(target_hwnd).is_ok() {
        global_safety().mark_launch_mouse_grace();
        if crate::uia_worker::is_foreground_matching_hwnd(target_hwnd) {
            return Ok(());
        }
    }
    Err("target window is not in the foreground".into())
}

fn any_modifier_down() -> bool {
    MODIFIER_VKS
        .iter()
        .any(|vk| (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000) != 0)
}

fn any_start_key_down() -> bool {
    any_modifier_down() || (unsafe { GetAsyncKeyState(VK_RETURN.0 as i32) } as u16 & 0x8000) != 0
}

/// Wait until physical Ctrl, Alt, Shift, and Win keys are released before typing/hotkeys.
pub fn wait_modifiers_released(cancel: &AtomicBool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(MODIFIER_WAIT_MAX_MS);
    while any_modifier_down() {
        check_stop_or_pause(cancel)?;
        if Instant::now() >= deadline {
            return Err("modifier keys stayed pressed (Ctrl/Alt/Shift/Win)".into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Wait until physical `Enter` and all modifiers (`Ctrl`, `Alt`, `Shift`, `Win`) are released
/// BEFORE arming `drive_active` so pressing Enter to launch a task never pauses Drive.
pub fn wait_start_keys_released() {
    let deadline = Instant::now() + Duration::from_millis(MODIFIER_WAIT_MAX_MS);
    while any_start_key_down() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
}

/// Wait up to 500 ms for physical mouse buttons (`L`/`R`/`M`) and modifier keys
/// (`Ctrl`, `Alt`, `Shift`, `Win`) to be released after clicking Approve or Resume
/// so the trailing button release never leaks into the target app.
pub fn wait_release_for_handoff() {
    let deadline = Instant::now() + Duration::from_millis(500);
    let buttons = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON];
    while Instant::now() < deadline {
        let btn_down = buttons
            .iter()
            .any(|vk| (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000) != 0);
        if !btn_down && !any_modifier_down() {
            return;
        }
        thread::sleep(Duration::from_millis(15));
    }
}

fn send_cursor_abs(x: i32, y: i32) -> Result<(), String> {
    let vd = virtual_desktop();
    let (nx, ny) = vd.normalize_point(x, y);
    send_inputs(&[make_mouse_input(
        nx,
        ny,
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )])
}

/// Smoothly move the virtual cursor along a visible ~150 ms path, checking `cancel`,
/// `paused`, and foreground focus along the way.
pub fn move_mouse_smooth(
    target_hwnd: isize,
    to_x: i32,
    to_y: i32,
    cancel: &AtomicBool,
) -> Result<(), String> {
    check_stop_or_pause(cancel)?;
    ensure_foreground_target(target_hwnd)?;

    let mut cur = POINT::default();
    let from = if unsafe { GetCursorPos(&mut cur) }.is_ok() {
        (cur.x, cur.y)
    } else {
        (to_x, to_y)
    };

    let path = interpolate_mouse_path(from, (to_x, to_y), MOUSE_MOVE_STEPS);
    let step_delay = Duration::from_millis(MOUSE_MOVE_DURATION_MS / path.len().max(1) as u64);

    for (px, py) in path {
        check_stop_or_pause(cancel)?;
        ensure_foreground_target(target_hwnd)?;
        send_cursor_abs(px, py)?;
        if step_delay.as_millis() > 0 {
            thread::sleep(step_delay);
        }
    }
    global_safety().mark_mouse_grace();
    Ok(())
}

/// Perform a real virtual mouse click (single, right, or double) at physical virtual-desktop `(x, y)`.
/// Strictly verifies `(x, y)` lies inside the target window's visible rect before moving/clicking.
pub fn click_at(
    target_hwnd: isize,
    x: i32,
    y: i32,
    right: bool,
    double: bool,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if let Some(vis) = crate::uia_worker::visible_window_rect(target_hwnd) {
        if !crate::safety_state::rect_contains(&vis, x, y) {
            return Err(format!(
                "click point ({x}, {y}) is outside target window visible bounds"
            ));
        }
    }
    move_mouse_smooth(target_hwnd, x, y, cancel)?;
    check_stop_or_pause(cancel)?;
    ensure_foreground_target(target_hwnd)?;

    let btn = if right {
        MouseButton::Right
    } else {
        MouseButton::Left
    };
    let clicks = if double && !right { 2 } else { 1 };
    let mut guard = InputGuard::new();

    for idx in 0..clicks {
        check_stop_or_pause(cancel)?;
        ensure_foreground_target(target_hwnd)?;
        guard.button_down(btn)?;
        thread::sleep(Duration::from_millis(18));
        guard.button_up(btn);
        if idx + 1 < clicks {
            thread::sleep(Duration::from_millis(55));
        }
    }
    global_safety().mark_mouse_grace();
    Ok(())
}

/// Scroll at physical coordinate `(x, y)` via mouse wheel `SendInput`.
pub fn scroll_wheel(
    target_hwnd: isize,
    x: i32,
    y: i32,
    direction: Direction,
    cancel: &AtomicBool,
) -> Result<(), String> {
    move_mouse_smooth(target_hwnd, x, y, cancel)?;
    check_stop_or_pause(cancel)?;
    ensure_foreground_target(target_hwnd)?;

    let notches = 3i32 * (WHEEL_DELTA as i32);
    let (flag, delta) = match direction {
        Direction::Up => (MOUSEEVENTF_WHEEL, notches as u32),
        Direction::Down => (MOUSEEVENTF_WHEEL, (-notches) as u32),
        Direction::Right => (MOUSEEVENTF_HWHEEL, notches as u32),
        Direction::Left => (MOUSEEVENTF_HWHEEL, (-notches) as u32),
    };
    send_inputs(&[make_mouse_input(0, 0, delta, flag)])?;
    global_safety().mark_mouse_grace();
    Ok(())
}

fn sleep_check_stop(total_ms: u64, cancel: &AtomicBool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(total_ms);
    while Instant::now() < deadline {
        check_stop_or_pause(cancel)?;
        let rem = deadline.saturating_duration_since(Instant::now());
        thread::sleep(rem.min(Duration::from_millis(10)));
    }
    check_stop_or_pause(cancel)
}

/// Type text in chunks of 20 characters, converting `\n` / `\r\n` to `Shift+Enter`,
/// and checking `cancel`, `paused`, and foreground focus between chunks and characters.
///
/// For printable ASCII (`0x20..=0x7E`), translates through the target window's keyboard layout
/// (`VkKeyScanExW` + `MapVirtualKeyExW`) and emits hardware virtual-key `INPUT` events
/// (wrapping `VK_SHIFT` in the RAII `InputGuard`) so Win11 Notepad (`RichEditD2DPT`) never
/// clobbers queued `VK_PACKET` Unicode slots. Falls back to `KEYEVENTF_UNICODE` with a
/// conservative `UNICODE_CHAR_PACING_MS` delay only for non-ASCII or non-Shift chords.
pub fn type_text_chunked(
    target_hwnd: isize,
    text: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    wait_modifiers_released(cancel)?;
    let target_tid = unsafe { GetWindowThreadProcessId(HWND(target_hwnd as *mut c_void), None) };
    let hkl = unsafe { GetKeyboardLayout(target_tid) };
    let segments = split_typing_chunks(text, TYPING_CHUNK_CHARS);

    for seg in segments {
        check_stop_or_pause(cancel)?;
        ensure_foreground_target(target_hwnd)?;

        match seg {
            TextSegment::Text(chunk) => {
                for ch in chunk.chars() {
                    check_stop_or_pause(cancel)?;
                    ensure_foreground_target(target_hwnd)?;

                    let scan_opt = if matches!(ch as u32, 0x20..=0x7E) {
                        Some(unsafe { VkKeyScanExW(ch as u16, hkl) })
                    } else {
                        None
                    };

                    match classify_char_input(ch, scan_opt) {
                        CharInputPlan::VirtualKey { vk, shift } => {
                            let vsc =
                                unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC, Some(hkl)) }
                                    as u16;
                            let mut guard = InputGuard::new();
                            let shift_spec = KeySpec {
                                vk: VK_SHIFT.0,
                                extended: false,
                            };
                            let key_spec = KeySpec {
                                vk,
                                extended: false,
                            };
                            if shift {
                                guard.key_down(shift_spec)?;
                            }
                            guard.key_down_with_scan(key_spec, vsc)?;
                            guard.key_up_with_scan(key_spec, vsc);
                            drop(guard);
                            sleep_check_stop(VK_CHAR_PACING_MS, cancel)?;
                        }
                        CharInputPlan::Unicode => {
                            let mut tmp = [0u16; 2];
                            let units = ch.encode_utf16(&mut tmp);
                            let mut inputs = Vec::with_capacity(units.len() * 2);
                            for &unit in units.iter() {
                                inputs.push(make_unicode_input(unit, false));
                                inputs.push(make_unicode_input(unit, true));
                            }
                            send_inputs(&inputs)?;
                            sleep_check_stop(UNICODE_CHAR_PACING_MS, cancel)?;
                        }
                    }
                }
            }
            TextSegment::ShiftEnter => {
                let mut guard = InputGuard::new();
                let shift = KeySpec {
                    vk: VK_SHIFT.0,
                    extended: false,
                };
                let enter = KeySpec {
                    vk: VK_RETURN.0,
                    extended: false,
                };
                guard.key_down(shift)?;
                guard.key_down(enter)?;
                thread::sleep(Duration::from_millis(16));
                guard.key_up(enter);
                guard.key_up(shift);
                drop(guard);
                sleep_check_stop(VK_CHAR_PACING_MS, cancel)?;
            }
        }
        sleep_check_stop(12, cancel)?;
    }
    Ok(())
}

/// Cleanly replace the focused browser control's contents after clicking it:
/// wait 60 ms focus settle -> `Ctrl+A` (50 ms settle) -> `BackSpace` (40 ms settle) ->
/// paced VK/Unicode typing.
pub fn replace_text_in_browser_via_drive(
    target_hwnd: isize,
    text: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    sleep_check_stop(60, cancel)?;
    press_key_chord(target_hwnd, "ctrl+a", cancel)?;
    sleep_check_stop(50, cancel)?;
    press_key_chord(target_hwnd, "backspace", cancel)?;
    sleep_check_stop(40, cancel)?;
    type_text_chunked(target_hwnd, text, cancel)
}

/// Cleanly replace the focused control's contents via `Ctrl+A`, settle, `BackSpace`, settle,
/// and paced chunked Unicode typing so WinUI 3 editors never concatenate old and new text.
pub fn replace_text_via_drive(
    target_hwnd: isize,
    text: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    press_key_chord(target_hwnd, "ctrl+a", cancel)?;
    sleep_check_stop(EDIT_CLEAR_SETTLE_MS, cancel)?;
    press_key_chord(target_hwnd, "backspace", cancel)?;
    sleep_check_stop(EDIT_CLEAR_SETTLE_MS, cancel)?;
    type_text_chunked(target_hwnd, text, cancel)
}

/// Press a keyboard chord (e.g., `"ctrl+s"`, `"tab"`, `"shift+tab"`, `"enter"`).
/// Uses an RAII `InputGuard` so every modifier and key is released cleanly on exit.
pub fn press_key_chord(target_hwnd: isize, keys: &str, cancel: &AtomicBool) -> Result<(), String> {
    let chord = parse_key_chord(keys)?;
    wait_modifiers_released(cancel)?;
    check_stop_or_pause(cancel)?;
    ensure_foreground_target(target_hwnd)?;

    let mut guard = InputGuard::new();
    for &modifier in &chord.modifiers {
        check_stop_or_pause(cancel)?;
        guard.key_down(modifier)?;
    }
    check_stop_or_pause(cancel)?;
    guard.key_down(chord.key)?;
    thread::sleep(Duration::from_millis(20));
    guard.key_up(chord.key);
    drop(guard);
    thread::sleep(Duration::from_millis(20));
    Ok(())
}

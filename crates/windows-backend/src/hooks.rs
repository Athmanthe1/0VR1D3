//! Dedicated Win32 low-level keyboard (`WH_KEYBOARD_LL`) and mouse (`WH_MOUSE_LL`)
//! hook thread (Spec M3, Windows only).
//!
//! Callbacks ONLY inspect injection flags + `dwExtraInfo`, update lock-free atomics
//! in [`crate::safety_state::global_safety`], and immediately return `CallNextHookEx`.
//! Zero locks, zero allocations, and `Esc` is never swallowed.

use crate::safety_state::{
    global_safety, is_physical_keyboard_event, is_physical_mouse_event, MouseEventKind,
    VK_PACKET_CODE,
};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT,
    WM_RBUTTONDOWN, WM_SYSKEYDOWN,
};

#[inline]
pub fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Read the current physical cursor position in virtual-desktop coordinates.
#[inline]
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        Some((pt.x, pt.y))
    } else {
        None
    }
}

unsafe extern "system" fn keyboard_hook_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Per Win32 WH_KEYBOARD_LL contract, when `ncode == HC_ACTION` and `lparam != 0`,
    // `lparam` points to a valid `KBDLLHOOKSTRUCT` for the duration of this call.
    // `on_key_event` is lock-free, allocation-free, and panic-free.
    if ncode == HC_ACTION as i32 && lparam.0 != 0 {
        let msg = wparam.0 as u32;
        // Only physical key-down events are forwarded: WM_KEYUP / WM_SYSKEYUP (e.g., trailing
        // Enter release after starting a Drive task) must NEVER pause Drive.
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        if is_down {
            let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            // Ignore VK_PACKET (0xE7) IME/Unicode synthetic packets unconditionally.
            if kb.vkCode != VK_PACKET_CODE {
                let physical = is_physical_keyboard_event(
                    kb.flags.0,
                    LLKHF_INJECTED.0,
                    LLKHF_LOWER_IL_INJECTED.0,
                    kb.dwExtraInfo,
                );
                global_safety().on_key_event(kb.vkCode, true, physical, tick_ms());
            }
        }
    }
    unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
}

unsafe extern "system" fn mouse_hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Per Win32 WH_MOUSE_LL contract, when `ncode == HC_ACTION` and `lparam != 0`,
    // `lparam` points to a valid `MSLLHOOKSTRUCT` for the duration of this call.
    // `on_mouse_event` is lock-free, allocation-free, and panic-free.
    if ncode == HC_ACTION as i32 && lparam.0 != 0 {
        let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let kind = match wparam.0 as u32 {
            WM_LBUTTONDOWN => MouseEventKind::LeftDown,
            WM_LBUTTONUP => MouseEventKind::LeftUp,
            WM_RBUTTONDOWN => MouseEventKind::RightDown,
            WM_MBUTTONDOWN => MouseEventKind::MiddleDown,
            WM_MOUSEWHEEL => MouseEventKind::Wheel,
            WM_MOUSEHWHEEL => MouseEventKind::HWheel,
            WM_MOUSEMOVE => MouseEventKind::Move,
            _ => return unsafe { CallNextHookEx(None, ncode, wparam, lparam) },
        };
        let physical = is_physical_mouse_event(
            ms.flags,
            LLMHF_INJECTED,
            LLMHF_LOWER_IL_INJECTED,
            ms.dwExtraInfo,
        );
        global_safety().on_mouse_event(kind, ms.pt.x, ms.pt.y, physical, tick_ms());
    }
    unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
}

/// RAII handle owning the dedicated `WH_KEYBOARD_LL` + `WH_MOUSE_LL` message-pump thread.
pub struct InputHookGuard {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl InputHookGuard {
    /// Install global low-level keyboard and mouse hooks on a dedicated Win32 message-pump thread.
    pub fn start() -> Result<Self, String> {
        let (tx, rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let handle = thread::Builder::new()
            .name("ovr1d3-input-hooks".into())
            .spawn(move || {
                // Force creation of the thread message queue before advertising `thread_id`.
                let mut msg = MSG::default();
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }
                let tid = unsafe { GetCurrentThreadId() };
                let hmod: Option<HINSTANCE> =
                    unsafe { GetModuleHandleW(None) }.ok().map(HINSTANCE::from);

                let kb_hook =
                    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), hmod, 0) };
                let kb_hook = match kb_hook {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = tx.send(Err(format!("SetWindowsHookExW(WH_KEYBOARD_LL): {e}")));
                        return;
                    }
                };

                let ms_hook =
                    unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hmod, 0) };
                let ms_hook = match ms_hook {
                    Ok(h) => h,
                    Err(e) => {
                        unsafe {
                            let _ = UnhookWindowsHookEx(kb_hook);
                        }
                        let _ = tx.send(Err(format!("SetWindowsHookExW(WH_MOUSE_LL): {e}")));
                        return;
                    }
                };

                let _ = tx.send(Ok(tid));

                loop {
                    let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                }

                unsafe {
                    let _ = UnhookWindowsHookEx(ms_hook);
                    let _ = UnhookWindowsHookEx(kb_hook);
                }
            })
            .map_err(|e| format!("failed to spawn hook thread: {e}"))?;

        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
                join: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err("hook thread exited before initialization".into())
            }
        }
    }
}

impl Drop for InputHookGuard {
    fn drop(&mut self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

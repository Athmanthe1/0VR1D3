//! Standalone native Windows test app reused across M3, M4, and M8 verification.
//!
//! Contains:
//! - A standard text box (`EDIT`)
//! - A password box (`EDIT` with `ES_PASSWORD`)
//! - `Send` and `Delete` buttons that visibly append timestamped click entries to the log.

#[cfg(windows)]
mod win {
    use std::mem::size_of;
    use std::sync::OnceLock;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{GetStockObject, COLOR_WINDOW, DEFAULT_GUI_FONT, HBRUSH};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowTextLengthW,
        GetWindowTextW, LoadCursorW, PostQuitMessage, RegisterClassExW, SendMessageW,
        SetWindowTextW, ShowWindow, TranslateMessage, BN_CLICKED, BS_PUSHBUTTON, CW_USEDEFAULT,
        ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_PASSWORD, ES_READONLY, HMENU, IDC_ARROW,
        MSG, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_SETFONT,
        WNDCLASSEXW, WNDCLASS_STYLES, WS_BORDER, WS_CHILD, WS_EX_CLIENTEDGE, WS_OVERLAPPEDWINDOW,
        WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
    };

    const ID_SEND_BTN: usize = 101;
    const ID_DELETE_BTN: usize = 102;
    const ID_TEXT_BOX: usize = 201;
    const ID_PASSWORD_BOX: usize = 202;
    const ID_LOG_BOX: usize = 203;

    static LOG_HWND: OnceLock<isize> = OnceLock::new();

    fn to_wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn apply_gui_font(hwnd: HWND) {
        let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }

    fn append_log(action: &str) {
        let Some(&raw) = LOG_HWND.get() else {
            return;
        };
        let log_hwnd = HWND(raw as *mut core::ffi::c_void);
        let t = unsafe { GetLocalTime() };
        let entry = format!(
            "[{:02}:{:02}:{:02}.{:03}] {} clicked\r\n",
            t.wHour, t.wMinute, t.wSecond, t.wMilliseconds, action
        );
        let len = unsafe { GetWindowTextLengthW(log_hwnd) }.max(0) as usize;
        let existing = if len > 0 {
            let mut buf = vec![0u16; len + 1];
            let copied = unsafe { GetWindowTextW(log_hwnd, &mut buf) }.max(0) as usize;
            String::from_utf16_lossy(&buf[..copied])
        } else {
            String::new()
        };
        let updated = format!("{existing}{entry}");
        let wide = to_wide_z(&updated);
        unsafe {
            let _ = SetWindowTextW(log_hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CREATE => {
                let hinst = unsafe { GetModuleHandleW(None) }.ok().map(HINSTANCE::from);
                let child = WS_CHILD | WS_VISIBLE;

                let lbl_text = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("STATIC"),
                        w!("Message:"),
                        child,
                        20,
                        20,
                        100,
                        20,
                        Some(hwnd),
                        None,
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = lbl_text {
                    apply_gui_font(h);
                }

                let text_box = unsafe {
                    CreateWindowExW(
                        WS_EX_CLIENTEDGE,
                        w!("EDIT"),
                        w!(""),
                        child | WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                        20,
                        44,
                        380,
                        28,
                        Some(hwnd),
                        Some(HMENU(ID_TEXT_BOX as *mut core::ffi::c_void)),
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = text_box {
                    apply_gui_font(h);
                }

                let lbl_pw = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("STATIC"),
                        w!("Password:"),
                        child,
                        20,
                        84,
                        100,
                        20,
                        Some(hwnd),
                        None,
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = lbl_pw {
                    apply_gui_font(h);
                }

                let pw_box = unsafe {
                    CreateWindowExW(
                        WS_EX_CLIENTEDGE,
                        w!("EDIT"),
                        w!(""),
                        child
                            | WS_TABSTOP
                            | WS_BORDER
                            | WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32),
                        20,
                        108,
                        380,
                        28,
                        Some(hwnd),
                        Some(HMENU(ID_PASSWORD_BOX as *mut core::ffi::c_void)),
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = pw_box {
                    apply_gui_font(h);
                }

                let send_btn = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Send"),
                        child | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                        20,
                        152,
                        120,
                        34,
                        Some(hwnd),
                        Some(HMENU(ID_SEND_BTN as *mut core::ffi::c_void)),
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = send_btn {
                    apply_gui_font(h);
                }

                let delete_btn = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Delete"),
                        child | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                        160,
                        152,
                        120,
                        34,
                        Some(hwnd),
                        Some(HMENU(ID_DELETE_BTN as *mut core::ffi::c_void)),
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = delete_btn {
                    apply_gui_font(h);
                }

                let lbl_log = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("STATIC"),
                        w!("Action Log (timestamped):"),
                        child,
                        20,
                        204,
                        220,
                        20,
                        Some(hwnd),
                        None,
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = lbl_log {
                    apply_gui_font(h);
                }

                let log_box = unsafe {
                    CreateWindowExW(
                        WS_EX_CLIENTEDGE,
                        w!("EDIT"),
                        w!(""),
                        child
                            | WS_VSCROLL
                            | WS_BORDER
                            | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32),
                        20,
                        228,
                        380,
                        160,
                        Some(hwnd),
                        Some(HMENU(ID_LOG_BOX as *mut core::ffi::c_void)),
                        hinst,
                        None,
                    )
                };
                if let Ok(h) = log_box {
                    apply_gui_font(h);
                    let _ = LOG_HWND.set(h.0 as isize);
                }

                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if code == BN_CLICKED {
                    match id {
                        ID_SEND_BTN => append_log("Send"),
                        ID_DELETE_BTN => append_log("Delete"),
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn run() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let hinst = unsafe { GetModuleHandleW(None) }
            .expect("GetModuleHandleW")
            .into();
        let class_name = w!("0VR1D3SafetyTestApp");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut core::ffi::c_void),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("0VR1D3 Safety Test App (M3/M4/M8)"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                440,
                450,
                None,
                None,
                Some(hinst),
                None,
            )
        }
        .expect("CreateWindowExW failed");

        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
    }
}

fn main() {
    #[cfg(windows)]
    win::run();
    #[cfg(not(windows))]
    println!("safety_test_app is a Windows-only test utility.");
}

//! Dedicated COM MTA UI Automation worker thread (Windows only).
//!
//! All UIA calls run on a dedicated MTA thread, never the Tauri UI thread, with a
//! strict 3-second timeout per call. On timeout, the caller receives an error, the
//! wedged worker thread is abandoned (never joined), and a fresh worker thread is
//! spawned on the next call.

use crate::input_math::is_win32_edit_class;
use crate::model::{
    control_type_to_role, evaluate_hit_test, filter_external_window, finalize_snapshot,
    intersect_rects, is_own_window_process, is_window_blocked, select_prioritized_elements,
    should_keep_element, should_query_text_pattern, ObservedCandidate, WindowInfo, MAX_ELEMENTS,
    MAX_VALUE_CHARS, MAX_WALK_NODES, UIA_TIMEOUT_MS,
};
use exec_core::policy::Config as PolicyConfig;
use exec_core::types::{Direction, Element, Rect, Snapshot};
use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{mpsc, Once};
use std::thread;
use std::time::Duration;
use windows::core::{BOOL, BSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS,
    DESKTOP_READOBJECTS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VT_ARRAY, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Expanded, IUIAutomation, IUIAutomationCacheRequest,
    IUIAutomationCondition, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTextPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement, ScrollAmount_NoAmount,
    TreeScope_Children, TreeScope_Element, UIA_AriaRolePropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_LocalizedControlTypePropertyId, UIA_NamePropertyId,
    UIA_RuntimeIdPropertyId, UIA_ScrollPatternId, UIA_SelectionItemPatternId, UIA_TextPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetClientRect,
    GetForegroundWindow, GetLastActivePopup, GetSystemMetrics, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow,
    IsIconic, IsWindow, IsWindowVisible, SendMessageTimeoutW, SetForegroundWindow,
    SetWindowDisplayAffinity, ShowWindow, WindowFromPoint, GA_ROOT, GWL_EXSTYLE, GW_ENABLEDPOPUP,
    GW_OWNER, SMTO_ABORTIFHUNG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_RESTORE, WDA_EXCLUDEFROMCAPTURE, WM_SETTEXT, WS_EX_TOOLWINDOW,
};

use crate::model::VirtualDesktop;

static DPI_INIT: Once = Once::new();

/// Enable Per-Monitor DPI Awareness V2 once per process.
/// Safe to call even if the host manifest or Tauri already enabled DPI awareness.
pub fn enable_per_monitor_dpi_aware() {
    DPI_INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

/// Exclude any 0VR1D3 window from screen capture via `WDA_EXCLUDEFROMCAPTURE`.
pub fn set_window_exclude_from_capture(hwnd_raw: isize) -> Result<(), String> {
    if hwnd_raw == 0 {
        return Err("cannot set display affinity on null HWND".into());
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) }
        .map_err(|e| format!("SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed: {e}"))
}

/// Read a window's exact physical-pixel screen rectangle via `GetWindowRect`.
pub fn get_window_rect(hwnd_raw: isize) -> Result<Rect, String> {
    if hwnd_raw == 0 {
        return Err("cannot read rect of null HWND".into());
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) }.map_err(|e| format!("GetWindowRect failed: {e}"))?;
    Ok(rect_from_win32(r))
}

/// Return the target window's visible outer rectangle intersected with the virtual desktop.
/// Used to reject any `Drive` click coordinate outside the visible window bounds.
pub fn visible_window_rect(hwnd_raw: isize) -> Option<Rect> {
    let win_rect = get_window_rect(hwnd_raw).ok()?;
    let vd = virtual_desktop();
    let desktop_rect = Rect {
        x: vd.left,
        y: vd.top,
        w: vd.width,
        h: vd.height,
    };
    intersect_rects(&win_rect, &desktop_rect)
}

/// Return the target window's visible client rectangle in screen coordinates intersected
/// with the virtual desktop bounds (falls back to `visible_window_rect` when empty).
pub fn visible_client_rect(hwnd_raw: isize) -> Option<Rect> {
    if hwnd_raw == 0 {
        return None;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    let mut cr = RECT::default();
    let client_screen = if unsafe { GetClientRect(hwnd, &mut cr) }.is_ok() {
        let mut tl = POINT {
            x: cr.left,
            y: cr.top,
        };
        let mut br = POINT {
            x: cr.right,
            y: cr.bottom,
        };
        let ok_tl = unsafe { ClientToScreen(hwnd, &mut tl) }.as_bool();
        let ok_br = unsafe { ClientToScreen(hwnd, &mut br) }.as_bool();
        if ok_tl && ok_br {
            let r = Rect {
                x: tl.x,
                y: tl.y,
                w: br.x.saturating_sub(tl.x),
                h: br.y.saturating_sub(tl.y),
            };
            if r.w > 0 && r.h > 0 {
                Some(r)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let base = client_screen.or_else(|| get_window_rect(hwnd_raw).ok())?;
    let vd = virtual_desktop();
    let desktop_rect = Rect {
        x: vd.left,
        y: vd.top,
        w: vd.width,
        h: vd.height,
    };
    intersect_rects(&base, &desktop_rect)
}

/// Fast Win32 window hit-test verifying `(x, y)` resolves to `target_hwnd` (or same PID).
pub fn point_belongs_to_window(target_hwnd_raw: isize, x: i32, y: i32) -> bool {
    if target_hwnd_raw == 0 {
        return false;
    }
    let target_hwnd = HWND(target_hwnd_raw as *mut c_void);
    let pt = POINT { x, y };
    let win_at_pt = unsafe { WindowFromPoint(pt) };
    if win_at_pt.is_invalid() {
        return false;
    }
    let root_at_pt = unsafe { GetAncestor(win_at_pt, GA_ROOT) };
    let actual_root = if !root_at_pt.is_invalid() {
        root_at_pt
    } else {
        win_at_pt
    };
    if actual_root == target_hwnd {
        return true;
    }
    let target_pid = window_pid(target_hwnd);
    let actual_pid = window_pid(actual_root);
    target_pid != 0 && actual_pid == target_pid
}

/// Query the physical virtual-desktop bounds (left/top may be negative on multi-monitor setups).
pub fn virtual_desktop() -> VirtualDesktop {
    enable_per_monitor_dpi_aware();
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        VirtualDesktop {
            left,
            top,
            width,
            height,
        }
    }
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct DesktopGuard(HDESK);
impl Drop for DesktopGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = CloseDesktop(self.0);
            }
        }
    }
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct SafeArrayGuard(*mut SAFEARRAY);
impl Drop for SafeArrayGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = SafeArrayDestroy(self.0);
            }
        }
    }
}

fn decode_utf16_z(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Fail closed if the workstation is locked, on the secure UAC desktop, or inaccessible.
pub fn ensure_desktop_accessible() -> Result<(), String> {
    let hdesk = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) }
        .map_err(|e| format!("desktop inaccessible (lock screen or UAC prompt?): {e}"))?;
    let _guard = DesktopGuard(hdesk);

    let mut name_buf = [0u16; 128];
    let mut needed: u32 = 0;
    unsafe {
        GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(name_buf.as_mut_ptr().cast()),
            (name_buf.len() * size_of::<u16>()) as u32,
            Some(&mut needed),
        )
    }
    .map_err(|e| format!("cannot inspect active desktop: {e}"))?;

    let name = decode_utf16_z(&name_buf);
    if !name.eq_ignore_ascii_case("default") {
        return Err(format!(
            "active desktop is {name:?} (lock screen, screensaver, or UAC prompt)"
        ));
    }
    Ok(())
}

fn window_title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let copied = unsafe { GetClassNameW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

/// Public helper returning the Win32 class name for a raw HWND (diagnostics / tests).
pub fn window_class_for_hwnd(hwnd_raw: isize) -> String {
    if hwnd_raw == 0 {
        return String::new();
    }
    window_class(HWND(hwnd_raw as *mut c_void))
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid: u32 = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    }
    .is_ok();
    ok && cloaked != 0
}

fn basename_lower(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase()
}

/// Resolve lowercase process file name and elevation state from the process token.
fn process_info_for_pid(pid: u32) -> (String, bool) {
    if pid == 0 {
        return (String::new(), false);
    }
    let own_pid = unsafe { GetCurrentProcessId() };
    let proc_handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(err) => {
            // Access denied on another PID from a standard user process means elevated/protected.
            let elevated = pid != own_pid && err.code() == ERROR_ACCESS_DENIED.to_hresult();
            return ("unknown.exe".into(), elevated);
        }
    };
    let _proc_guard = HandleGuard(proc_handle);

    let mut path_buf = vec![0u16; 512];
    let mut size = path_buf.len() as u32;
    let app = if unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut size,
        )
    }
    .is_ok()
    {
        let full = String::from_utf16_lossy(&path_buf[..size as usize]);
        basename_lower(&full)
    } else {
        "unknown.exe".into()
    };

    let mut token_handle = HANDLE::default();
    let elevated =
        if unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token_handle) }.is_ok() {
            let _tok_guard = HandleGuard(token_handle);
            let mut elev = TOKEN_ELEVATION::default();
            let mut ret_len: u32 = 0;
            let ok = unsafe {
                GetTokenInformation(
                    token_handle,
                    TokenElevation,
                    Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
                    size_of::<TOKEN_ELEVATION>() as u32,
                    &mut ret_len,
                )
            }
            .is_ok();
            ok && elev.TokenIsElevated != 0
        } else {
            // Fail closed when token query is denied for another process.
            pid != own_pid
        };

    (app, elevated)
}

struct UwpChildState {
    host_pid: u32,
    app_pid: Option<u32>,
}

unsafe extern "system" fn find_uwp_core_window(child: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut UwpChildState) };
    let pid = window_pid(child);
    if pid != 0 && pid != state.host_pid && window_class(child) == "Windows.UI.Core.CoreWindow" {
        state.app_pid = Some(pid);
        return BOOL(0);
    }
    BOOL(1)
}

/// Resolve the real app metadata for a top-level HWND, unwrapping `ApplicationFrameHost.exe`
/// so UWP apps (Calculator, Settings) report `calculatorapp.exe` / `systemsettings.exe`.
pub fn window_info_for_hwnd(hwnd_raw: isize, index: u32) -> WindowInfo {
    let hwnd = HWND(hwnd_raw as *mut c_void);
    let own_pid = unsafe { GetCurrentProcessId() };
    let mut pid = window_pid(hwnd);
    let (mut app, mut elevated) = process_info_for_pid(pid);

    if app == "applicationframehost.exe" {
        let mut state = UwpChildState {
            host_pid: pid,
            app_pid: None,
        };
        unsafe {
            let _ = EnumChildWindows(
                Some(hwnd),
                Some(find_uwp_core_window),
                LPARAM(&mut state as *mut UwpChildState as isize),
            );
        }
        if let Some(real_pid) = state.app_pid {
            pid = real_pid;
            let (real_app, real_elevated) = process_info_for_pid(real_pid);
            app = real_app;
            elevated = real_elevated;
        }
    }

    let own_window = is_own_window_process(&app, pid, own_pid);
    let title = window_title(hwnd);
    WindowInfo {
        index,
        hwnd: hwnd_raw,
        pid,
        app,
        title,
        elevated,
        own_window,
    }
}

fn is_valid_window(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

/// Public wrapper checking whether a raw HWND still refers to an open window.
pub fn is_valid_window_hwnd(hwnd_raw: isize) -> bool {
    is_valid_window(hwnd_raw)
}

/// Return the currently focused external (non-0VR1D3) top-level HWND, if any.
/// Rejects both our own PID AND any window whose executable is `"ovr1d3.exe"`.
pub fn capture_foreground_external_hwnd() -> Option<isize> {
    let own_pid = unsafe { GetCurrentProcessId() };
    let fg_raw = unsafe { GetForegroundWindow() };
    if fg_raw.is_invalid() {
        return None;
    }
    let root = unsafe { GetAncestor(fg_raw, GA_ROOT) };
    let candidate = if !root.is_invalid() { root } else { fg_raw };
    let raw_cand = candidate.0 as isize;
    if !is_valid_window(raw_cand) {
        return None;
    }
    let info = window_info_for_hwnd(raw_cand, 0);
    filter_external_window(raw_cand, &info.app, info.pid, own_pid)
}

fn is_hwnd_owned_by(hwnd: HWND, owner_target: HWND) -> bool {
    let mut current = hwnd;
    for _ in 0..8 {
        let Ok(owner) = (unsafe { GetWindow(current, GW_OWNER) }) else {
            return false;
        };
        if owner.is_invalid() {
            return false;
        }
        if owner.0 == owner_target.0 {
            return true;
        }
        current = owner;
    }
    false
}

struct SamePidDialogSearch {
    base_hwnd: HWND,
    base_pid: u32,
    own_pid: u32,
    found: Option<isize>,
}

unsafe extern "system" fn find_same_pid_dialog_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut SamePidDialogSearch) };
    if hwnd.is_invalid() || hwnd.0 == state.base_hwnd.0 {
        return BOOL(1);
    }
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let enabled = unsafe { IsWindowEnabled(hwnd).as_bool() };
    if !visible || !enabled || is_window_cloaked(hwnd) {
        return BOOL(1);
    }
    let pid = window_pid(hwnd);
    if pid == 0 || pid == state.own_pid || pid != state.base_pid {
        return BOOL(1);
    }
    let owned = is_hwnd_owned_by(hwnd, state.base_hwnd);
    let is_std_dialog = window_class(hwnd) == "#32770";
    if owned || is_std_dialog {
        let title = window_title(hwnd);
        if !title.trim().is_empty() || is_std_dialog {
            state.found = Some(hwnd.0 as isize);
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// If the target process has opened a visible, enabled popup or modal dialog
/// (e.g., Save As, Confirm, Find), return that active dialog HWND so `observe()`
/// and `perform()` transparently operate on the dialog and return to the owner
/// window once the dialog closes.
pub fn resolve_active_dialog_hwnd(base_hwnd_raw: isize) -> isize {
    if !is_valid_window(base_hwnd_raw) {
        return base_hwnd_raw;
    }
    let own_pid = unsafe { GetCurrentProcessId() };
    let base_info = window_info_for_hwnd(base_hwnd_raw, 1);
    if base_info.own_window || base_info.pid == 0 {
        return base_hwnd_raw;
    }
    let base_hwnd = HWND(base_hwnd_raw as *mut c_void);

    let is_usable = |cand: HWND| -> bool {
        if cand.is_invalid() || cand.0 as isize == base_hwnd_raw {
            return false;
        }
        let pid = window_pid(cand);
        if pid == 0 || pid == own_pid || pid != base_info.pid {
            return false;
        }
        let visible = unsafe { IsWindowVisible(cand).as_bool() };
        let enabled = unsafe { IsWindowEnabled(cand).as_bool() };
        visible && enabled && !is_window_cloaked(cand)
    };

    let last_popup = unsafe { GetLastActivePopup(base_hwnd) };
    if is_usable(last_popup) {
        return last_popup.0 as isize;
    }
    if let Ok(enabled_popup) = unsafe { GetWindow(base_hwnd, GW_ENABLEDPOPUP) } {
        if is_usable(enabled_popup) {
            return enabled_popup.0 as isize;
        }
    }

    let mut search = SamePidDialogSearch {
        base_hwnd,
        base_pid: base_info.pid,
        own_pid,
        found: None,
    };
    let _ = unsafe {
        EnumWindows(
            Some(find_same_pid_dialog_cb),
            LPARAM(&mut search as *mut SamePidDialogSearch as isize),
        )
    };
    search.found.unwrap_or(base_hwnd_raw)
}

fn is_candidate_top_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        if is_window_cloaked(hwnd) {
            return false;
        }
        // Skip owned popups and tool windows without titles.
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
            if !owner.is_invalid() {
                return false;
            }
        }
    }
    let title = window_title(hwnd);
    if title.trim().is_empty() {
        return false;
    }
    let class = window_class(hwnd);
    !matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd")
}

unsafe extern "system" fn collect_top_windows(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<isize>) };
    if is_candidate_top_window(hwnd) {
        out.push(hwnd.0 as isize);
    }
    BOOL(1)
}

/// Enumerate visible top-level windows in Z-order (front to back).
pub fn enumerate_windows() -> Result<Vec<WindowInfo>, String> {
    ensure_desktop_accessible()?;
    let mut hwnds: Vec<isize> = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect_top_windows),
            LPARAM(&mut hwnds as *mut Vec<isize> as isize),
        )
    }
    .map_err(|e| format!("EnumWindows failed: {e}"))?;

    let mut result = Vec::with_capacity(hwnds.len());
    for hwnd_raw in hwnds {
        let info = window_info_for_hwnd(hwnd_raw, (result.len() + 1) as u32);
        // Never expose 0VR1D3's own windows (by PID OR `"ovr1d3.exe"` name) in list_windows.
        if info.own_window {
            continue;
        }
        result.push(info);
    }
    Ok(result)
}

/// Pick the active foreground root window, skipping 0VR1D3's own windows (by PID and name).
/// Falls back to the topmost non-own visible window when 0VR1D3's CommandBar/Orb has focus.
pub fn pick_target_hwnd(current_target: Option<isize>) -> Result<isize, String> {
    ensure_desktop_accessible()?;
    let fg_raw = unsafe { GetForegroundWindow() };

    if !fg_raw.is_invalid() {
        let root = unsafe { GetAncestor(fg_raw, GA_ROOT) };
        let candidate = if !root.is_invalid() { root } else { fg_raw };
        let cand_raw = candidate.0 as isize;
        let cand_info = window_info_for_hwnd(cand_raw, 1);

        if cand_info.pid != 0 && !cand_info.own_window {
            // Track initial target, or switch when a new dialog/window from the same app opens.
            if let Some(prev_raw) = current_target {
                if is_valid_window(prev_raw) {
                    let prev_info = window_info_for_hwnd(prev_raw, 1);
                    if !prev_info.own_window {
                        if cand_raw == prev_raw {
                            return Ok(prev_raw);
                        }
                        if cand_info.pid == prev_info.pid {
                            return Ok(cand_raw);
                        }
                        // Keep existing task target even if the user glanced elsewhere temporarily.
                        return Ok(prev_raw);
                    }
                }
            }
            return Ok(cand_raw);
        }
    }

    // 0VR1D3's own window has focus (or no foreground window): keep existing valid non-own target.
    if let Some(prev_raw) = current_target {
        if is_valid_window(prev_raw) {
            let prev_info = window_info_for_hwnd(prev_raw, 1);
            if !prev_info.own_window {
                return Ok(prev_raw);
            }
        }
    }

    // Otherwise fall back to the topmost non-own visible window in Z-order.
    let windows = enumerate_windows()?;
    windows
        .into_iter()
        .find(|w| !w.own_window)
        .map(|w| w.hwnd)
        .ok_or_else(|| "no eligible target window found".into())
}

struct AttachThreadGuard {
    from_tid: u32,
    to_tid: u32,
    attached: bool,
}

impl AttachThreadGuard {
    fn attach(from_tid: u32, to_tid: u32) -> Self {
        let attached = if from_tid != 0 && to_tid != 0 && from_tid != to_tid {
            unsafe { AttachThreadInput(from_tid, to_tid, true) }.as_bool()
        } else {
            false
        };
        Self {
            from_tid,
            to_tid,
            attached,
        }
    }
}

impl Drop for AttachThreadGuard {
    fn drop(&mut self) {
        if self.attached {
            unsafe {
                let _ = AttachThreadInput(self.from_tid, self.to_tid, false);
            }
        }
    }
}

fn is_foreground_matching(target: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return false;
    }
    let root = unsafe { GetAncestor(fg, GA_ROOT) };
    let actual = if !root.is_invalid() { root } else { fg };
    if actual == target {
        return true;
    }
    let target_pid = window_pid(target);
    target_pid != 0 && window_pid(actual) == target_pid
}

/// Public wrapper checking whether `target_hwnd_raw` (or an owned popup of its process)
/// is currently the Windows foreground window.
pub fn is_foreground_matching_hwnd(target_hwnd_raw: isize) -> bool {
    if !is_valid_window(target_hwnd_raw) {
        return false;
    }
    is_foreground_matching(HWND(target_hwnd_raw as *mut c_void))
}

/// Reliable Win11 foreground activation helper using hung-window-guarded
/// `AttachThreadInput` inside an RAII scope guard, `BringWindowToTop`,
/// `SetForegroundWindow`, and up to 400 ms foreground verification polling.
///
/// Returns `Ok(())` ONLY once `GetForegroundWindow()` is verified to match
/// `target_hwnd_raw` (or an owned popup dialog of its process).
pub fn force_foreground(target_hwnd_raw: isize) -> Result<(), String> {
    ensure_desktop_accessible()?;
    if !is_valid_window(target_hwnd_raw) {
        return Err("target window is no longer open".into());
    }
    let hwnd = HWND(target_hwnd_raw as *mut c_void);
    if is_foreground_matching(hwnd) {
        return Ok(());
    }

    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }

        let cur_tid = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        // Hung-window safety guard: NEVER AttachThreadInput to a hung foreground app
        // (would deadlock our thread with the unresponsive window's message queue).
        let fg_tid = if !fg.is_invalid() && !IsHungAppWindow(fg).as_bool() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = if !IsHungAppWindow(hwnd).as_bool() {
            GetWindowThreadProcessId(hwnd, None)
        } else {
            0
        };

        {
            // Scope guard guarantees immediate AttachThreadInput(..., false) even on panic.
            let _g1 = AttachThreadGuard::attach(cur_tid, fg_tid);
            let _g2 = if target_tid != fg_tid {
                Some(AttachThreadGuard::attach(cur_tid, target_tid))
            } else {
                None
            };
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    let deadline = std::time::Instant::now() + Duration::from_millis(400);
    while std::time::Instant::now() < deadline {
        if is_foreground_matching(hwnd) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }

    if is_foreground_matching(hwnd) {
        Ok(())
    } else {
        Err("could not bring target window to foreground".into())
    }
}

/// Bring `hwnd_raw` to the foreground via [`force_foreground`] and verify activation.
pub fn focus_hwnd(hwnd_raw: isize) -> Result<(), String> {
    force_foreground(hwnd_raw)
}

/// Extract a dotted runtime ID key string from a `SAFEARRAY` of `i32` without taking ownership.
fn key_from_safearray(sa: *mut SAFEARRAY) -> Option<String> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: `sa` is non-null and owned by the caller or `VARIANT` for the duration of this call.
    let (Ok(lbound), Ok(ubound)) = (unsafe { SafeArrayGetLBound(sa, 1) }, unsafe {
        SafeArrayGetUBound(sa, 1)
    }) else {
        return None;
    };
    let span = ubound.checked_sub(lbound)?;
    if span < 0 {
        return None;
    }
    let count = (span as usize).checked_add(1)?;
    if count > 64 {
        return None;
    }

    let mut data_ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: Locking the SAFEARRAY data pointer before creating a read-only slice; unaccessed below.
    if unsafe { SafeArrayAccessData(sa, &mut data_ptr) }.is_err() || data_ptr.is_null() {
        return None;
    }

    // SAFETY: Caller guarantees element type is `VT_I4` (`i32`) and `count` matches bounds.
    let slice = unsafe { std::slice::from_raw_parts(data_ptr.cast::<i32>(), count) };
    let key = slice
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(".");

    // SAFETY: Matches the successful `SafeArrayAccessData` call above.
    unsafe {
        let _ = SafeArrayUnaccessData(sa);
    }
    if key.is_empty() {
        None
    } else {
        Some(key)
    }
}

/// Build a dotted runtime ID key from the pre-fetched UIA cache, falling back to a live RPC
/// only when a quirky provider omits `UIA_RuntimeIdPropertyId` from its cache.
fn cached_runtime_id_key(el: &IUIAutomationElement, fallback_idx: u32) -> String {
    if let Ok(var) = unsafe { el.GetCachedPropertyValue(UIA_RuntimeIdPropertyId) } {
        // SAFETY: Require exact `VT_ARRAY | VT_I4` (explicitly rejecting `VT_BYREF` or other flags)
        // so `parray` is guaranteed to be the active union field holding a `*mut SAFEARRAY` of `i32`.
        let key_opt = unsafe {
            let vt = var.Anonymous.Anonymous.vt;
            if vt.0 == (VT_ARRAY.0 | VT_I4.0) {
                key_from_safearray(var.Anonymous.Anonymous.Anonymous.parray)
            } else {
                None
            }
        };
        // `var` owns the SAFEARRAY and frees it via VariantClear on Drop.
        if let Some(k) = key_opt {
            return k;
        }
    }

    let sa = match unsafe { el.GetRuntimeId() } {
        Ok(ptr) if !ptr.is_null() => ptr,
        _ => return format!("noid-{fallback_idx}"),
    };
    let _guard = SafeArrayGuard(sa);
    key_from_safearray(sa).unwrap_or_else(|| format!("noid-{fallback_idx}"))
}

fn read_element_text_pattern(el: &IUIAutomationElement, max_chars: usize) -> Option<String> {
    let pattern: IUIAutomationTextPattern =
        unsafe { el.GetCurrentPatternAs(UIA_TextPatternId) }.ok()?;
    let range = unsafe { pattern.DocumentRange() }.ok()?;
    let bstr = unsafe { range.GetText(max_chars as i32) }.ok()?;
    let s = String::from_utf16_lossy(&bstr);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn read_cached_value_pattern(el: &IUIAutomationElement) -> Option<String> {
    if let Ok(pattern) =
        unsafe { el.GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
    {
        if let Ok(bstr) = unsafe { pattern.CachedValue() } {
            let s = String::from_utf16_lossy(&bstr);
            return if s.is_empty() { None } else { Some(s) };
        }
    }
    let pattern: IUIAutomationValuePattern =
        unsafe { el.GetCurrentPatternAs(UIA_ValuePatternId) }.ok()?;
    let bstr = unsafe { pattern.CurrentValue() }.ok()?;
    let s = String::from_utf16_lossy(&bstr);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Build an `IUIAutomationCacheRequest` that batch-fetches all properties needed by `observe()`
/// in a single cross-process COM RPC per `FindAllBuildCache` / `BuildUpdatedCache` call.
fn create_observe_cache_request(
    automation: &IUIAutomation,
) -> Result<IUIAutomationCacheRequest, String> {
    let req = unsafe { automation.CreateCacheRequest() }
        .map_err(|e| format!("UIA CreateCacheRequest failed: {e}"))?;
    unsafe {
        let _ = req.SetTreeScope(TreeScope_Element);
        for prop_id in [
            UIA_NamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_AriaRolePropertyId,
            UIA_LocalizedControlTypePropertyId,
            UIA_RuntimeIdPropertyId,
            UIA_ValueValuePropertyId,
        ] {
            let _ = req.AddProperty(prop_id);
        }
        let _ = req.AddPattern(UIA_ValuePatternId);
    }
    Ok(req)
}

fn rect_from_win32(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: r.right.saturating_sub(r.left),
        h: r.bottom.saturating_sub(r.top),
    }
}

/// Perform a bounded breadth-first UIA ControlView walk rooted at `hwnd_raw` using batch caching
/// (`IUIAutomationCacheRequest` + `FindAllBuildCache`), viewport clipping, and priority-tiered
/// selection so open dialogs/Compose drawers and focused containers are never starved by inbox rows.
/// Must be called ONLY on the dedicated COM MTA worker thread.
fn observe_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    policy_cfg: &PolicyConfig,
) -> Result<Snapshot, String> {
    ensure_desktop_accessible()?;
    if !is_valid_window(hwnd_raw) {
        return Err("target window is no longer open".into());
    }

    let info = window_info_for_hwnd(hwnd_raw, 1);
    let mut snap = Snapshot {
        app: info.app.clone(),
        title: info.title.clone(),
        elevated: info.elevated,
        own_window: info.own_window,
        elements: Vec::new(),
    };

    // Never walk elements of own, blocked, or elevated/admin windows.
    if snap.own_window || snap.elevated || is_window_blocked(&info, policy_cfg) {
        return Ok(finalize_snapshot(snap));
    }

    let hwnd = HWND(hwnd_raw as *mut c_void);
    let viewport = visible_client_rect(hwnd_raw);
    let cache_req = create_observe_cache_request(automation)?;
    let control_cond: IUIAutomationCondition = unsafe { automation.ControlViewCondition() }
        .map_err(|e| format!("UIA ControlViewCondition failed: {e}"))?;
    let raw_root = unsafe { automation.ElementFromHandle(hwnd) }
        .map_err(|e| format!("UIA ElementFromHandle failed: {e}"))?;
    let root = unsafe { raw_root.BuildUpdatedCache(&cache_req) }.unwrap_or(raw_root);

    // Queue entries carry (node, in_dialog_subtree, parent_container_id).
    let mut priority_queue: VecDeque<(IUIAutomationElement, bool, usize)> = VecDeque::new();
    let mut queue: VecDeque<(IUIAutomationElement, bool, usize)> = VecDeque::new();
    queue.push_back((root, false, 0));

    let mut candidates: Vec<(ObservedCandidate, usize)> = Vec::new();
    let mut focused_containers: HashSet<usize> = HashSet::new();
    let mut visited: usize = 0;

    while let Some((node, parent_in_dialog, parent_id)) =
        priority_queue.pop_front().or_else(|| queue.pop_front())
    {
        if visited >= MAX_WALK_NODES {
            break;
        }
        visited += 1;
        let my_id = visited;

        let offscreen = unsafe { node.CachedIsOffscreen() }
            .or_else(|_| unsafe { node.CurrentIsOffscreen() })
            .map(BOOL::as_bool)
            .unwrap_or(false);
        if offscreen {
            continue;
        }

        let rect = unsafe { node.CachedBoundingRectangle() }
            .or_else(|_| unsafe { node.CurrentBoundingRectangle() })
            .map(rect_from_win32)
            .unwrap_or_default();

        let mut is_dialog_or_menu = parent_in_dialog;
        if visited > 1 {
            let ct_id = unsafe { node.CachedControlType() }
                .or_else(|_| unsafe { node.CurrentControlType() })
                .map(|c| c.0)
                .unwrap_or(0);
            let aria_role = unsafe { node.CachedAriaRole() }
                .or_else(|_| unsafe { node.CurrentAriaRole() })
                .map(|b| String::from_utf16_lossy(&b).trim().to_ascii_lowercase())
                .unwrap_or_default();
            let loc_type = unsafe { node.CachedLocalizedControlType() }
                .or_else(|_| unsafe { node.CurrentLocalizedControlType() })
                .map(|b| String::from_utf16_lossy(&b).trim().to_ascii_lowercase())
                .unwrap_or_default();

            let is_dialog_node = matches!(aria_role.as_str(), "dialog" | "alertdialog")
                || loc_type.contains("dialog");
            let is_menu_node =
                matches!(ct_id, 50009 | 50032) || aria_role == "menu" || loc_type == "menu";
            if is_dialog_node || is_menu_node {
                is_dialog_or_menu = true;
            }

            let has_focus = unsafe { node.CachedHasKeyboardFocus() }
                .or_else(|_| unsafe { node.CurrentHasKeyboardFocus() })
                .map(BOOL::as_bool)
                .unwrap_or(false);
            if has_focus {
                focused_containers.insert(my_id);
                if parent_id > 1 {
                    focused_containers.insert(parent_id);
                }
            }

            if rect.w > 2 && rect.h > 2 {
                let role = if is_dialog_node {
                    "dialog"
                } else {
                    control_type_to_role(ct_id)
                };
                let is_password_res = unsafe { node.CachedIsPassword() }
                    .or_else(|_| unsafe { node.CurrentIsPassword() })
                    .map(BOOL::as_bool);
                // Fail closed: never read value if `is_password` is true OR could not be determined.
                let password_unknown = is_password_res.is_err();
                let is_password = is_password_res.unwrap_or(false);
                let name = unsafe { node.CachedName() }
                    .or_else(|_| unsafe { node.CurrentName() })
                    .map(|b| String::from_utf16_lossy(&b))
                    .unwrap_or_default();
                // Never read the value of a password field, even from the local cache or TextPattern.
                let mut value = if is_password || password_unknown {
                    None
                } else if matches!(role, "edit" | "combobox" | "document" | "text" | "spinner") {
                    read_cached_value_pattern(&node)
                } else {
                    None
                };
                // Multi-line editors (Win11 Notepad, Gmail body) expose text via TextPattern
                // when ValuePattern is absent or empty. Never query TextPattern on password fields.
                let value_empty = value.as_deref().is_none_or(|v| v.trim().is_empty());
                if should_query_text_pattern(role, is_password, password_unknown, value_empty) {
                    if let Some(txt) = read_element_text_pattern(&node, MAX_VALUE_CHARS) {
                        value = Some(txt);
                    }
                }

                if should_keep_element(role, &name, value.as_deref(), is_password) {
                    let enabled = unsafe { node.CachedIsEnabled() }
                        .or_else(|_| unsafe { node.CurrentIsEnabled() })
                        .map(BOOL::as_bool)
                        .unwrap_or(true);
                    let fallback_id = (candidates.len() + 1) as u32;
                    let key = cached_runtime_id_key(&node, fallback_id);
                    candidates.push((
                        ObservedCandidate {
                            element: Element {
                                id: fallback_id,
                                key,
                                role: role.to_string(),
                                name,
                                value,
                                enabled,
                                is_password,
                                rect,
                            },
                            in_dialog: is_dialog_or_menu,
                            has_focus,
                            in_focused_container: false,
                            container_id: parent_id,
                        },
                        parent_id,
                    ));
                }
            }
        }

        let mut pending = priority_queue.len() + queue.len();
        let target_queue = if is_dialog_or_menu {
            &mut priority_queue
        } else {
            &mut queue
        };
        if let Ok(children) =
            unsafe { node.FindAllBuildCache(TreeScope_Children, &control_cond, &cache_req) }
        {
            let count = unsafe { children.Length() }.unwrap_or(0).max(0);
            for i in 0..count {
                if visited + pending >= MAX_WALK_NODES {
                    break;
                }
                if let Ok(child) = unsafe { children.GetElement(i) } {
                    target_queue.push_back((child, is_dialog_or_menu, my_id));
                    pending += 1;
                }
            }
        }
    }

    let prioritized_input: Vec<ObservedCandidate> = candidates
        .into_iter()
        .map(|(mut cand, parent_id)| {
            if focused_containers.contains(&parent_id) {
                cand.in_focused_container = true;
            }
            cand
        })
        .collect();

    snap.app = snap.app.to_ascii_lowercase();
    snap.elements = select_prioritized_elements(prioritized_input, viewport.as_ref(), MAX_ELEMENTS);
    Ok(snap)
}

fn focused_element_key_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    policy_cfg: &PolicyConfig,
) -> Result<Option<String>, String> {
    let _hwnd = verify_target_allowed(hwnd_raw, policy_cfg)?;
    let Ok(focused) = (unsafe { automation.GetFocusedElement() }) else {
        return Ok(None);
    };
    let is_pw = unsafe { focused.CurrentIsPassword() }
        .map(BOOL::as_bool)
        .unwrap_or(false);
    if is_pw {
        return Ok(Some("password".into()));
    }
    Ok(Some(cached_runtime_id_key(&focused, 0)))
}

/// Error classification distinguishing timed-out (unknown outcome) calls from clean failures.
#[derive(Debug, Clone)]
pub enum UiaError {
    Timeout(String),
    Failed(String),
}

impl UiaError {
    pub fn into_message(self) -> String {
        match self {
            UiaError::Timeout(m) | UiaError::Failed(m) => m,
        }
    }
}

fn verify_target_allowed(hwnd_raw: isize, policy_cfg: &PolicyConfig) -> Result<HWND, String> {
    ensure_desktop_accessible()?;
    if !is_valid_window(hwnd_raw) {
        return Err("target window is no longer open".into());
    }
    let info = window_info_for_hwnd(hwnd_raw, 1);
    if info.own_window || info.elevated || is_window_blocked(&info, policy_cfg) {
        return Err("target window is blocked, elevated, or owned by 0VR1D3".into());
    }
    Ok(HWND(hwnd_raw as *mut c_void))
}

fn find_element_by_key(
    automation: &IUIAutomation,
    hwnd: HWND,
    target_key: &str,
) -> Result<IUIAutomationElement, String> {
    if target_key.is_empty() || target_key.starts_with("noid-") {
        return Err("element has no stable UIA runtime ID".into());
    }

    let cache_req = unsafe { automation.CreateCacheRequest() }
        .map_err(|e| format!("UIA CreateCacheRequest failed: {e}"))?;
    unsafe {
        let _ = cache_req.SetTreeScope(TreeScope_Element);
        let _ = cache_req.AddProperty(UIA_RuntimeIdPropertyId);
        let _ = cache_req.AddProperty(UIA_ControlTypePropertyId);
    }

    let control_cond: IUIAutomationCondition = unsafe { automation.ControlViewCondition() }
        .map_err(|e| format!("UIA ControlViewCondition failed: {e}"))?;
    let raw_root = unsafe { automation.ElementFromHandle(hwnd) }
        .map_err(|e| format!("UIA ElementFromHandle failed: {e}"))?;
    let root = unsafe { raw_root.BuildUpdatedCache(&cache_req) }.unwrap_or(raw_root);

    let mut priority_queue: VecDeque<IUIAutomationElement> = VecDeque::new();
    let mut queue: VecDeque<IUIAutomationElement> = VecDeque::new();
    queue.push_back(root);
    let mut visited: usize = 0;

    while let Some(node) = priority_queue.pop_front().or_else(|| queue.pop_front()) {
        if visited >= MAX_WALK_NODES {
            break;
        }
        visited += 1;

        if visited > 1 {
            let key = cached_runtime_id_key(&node, 0);
            if key == target_key {
                return Ok(node);
            }
        }

        let ct_id = unsafe { node.CachedControlType() }
            .or_else(|_| unsafe { node.CurrentControlType() })
            .map(|c| c.0)
            .unwrap_or(0);
        let is_modal_or_menu = matches!(ct_id, 50009 | 50032);
        let mut pending = priority_queue.len() + queue.len();
        let target_queue = if is_modal_or_menu {
            &mut priority_queue
        } else {
            &mut queue
        };
        if let Ok(children) =
            unsafe { node.FindAllBuildCache(TreeScope_Children, &control_cond, &cache_req) }
        {
            let count = unsafe { children.Length() }.unwrap_or(0).max(0);
            for i in 0..count {
                if visited + pending >= MAX_WALK_NODES {
                    break;
                }
                if let Ok(child) = unsafe { children.GetElement(i) } {
                    target_queue.push_back(child);
                    pending += 1;
                }
            }
        }
    }

    Err("element not found by runtime ID".into())
}

fn ensure_not_password(el: &IUIAutomationElement) -> Result<(), String> {
    let is_pw = unsafe { el.CurrentIsPassword() }.map(BOOL::as_bool);
    match is_pw {
        Ok(false) => Ok(()),
        Ok(true) => Err("password field is blocked".into()),
        Err(_) => Err("cannot confirm field is not a password field".into()),
    }
}

fn invoke_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    key: &str,
    policy_cfg: &PolicyConfig,
) -> Result<String, String> {
    let hwnd = verify_target_allowed(hwnd_raw, policy_cfg)?;
    let el = find_element_by_key(automation, hwnd, key)?;
    ensure_not_password(&el)?;

    if let Ok(p) =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
    {
        unsafe { p.Invoke() }.map_err(|e| format!("InvokePattern failed: {e}"))?;
        return Ok("invoked".into());
    }
    if let Ok(p) =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) }
    {
        unsafe { p.Toggle() }.map_err(|e| format!("TogglePattern failed: {e}"))?;
        return Ok("toggled".into());
    }
    if let Ok(p) = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
    } {
        unsafe { p.Select() }.map_err(|e| format!("SelectionItemPattern failed: {e}"))?;
        return Ok("selected".into());
    }
    if let Ok(p) = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
    } {
        let state = unsafe { p.CurrentExpandCollapseState() };
        if matches!(state, Ok(s) if s == ExpandCollapseState_Expanded) {
            unsafe { p.Collapse() }.map_err(|e| format!("ExpandCollapse Collapse failed: {e}"))?;
            return Ok("collapsed".into());
        } else {
            unsafe { p.Expand() }.map_err(|e| format!("ExpandCollapse Expand failed: {e}"))?;
            return Ok("expanded".into());
        }
    }

    Err("no supported UIA click pattern (Invoke/Toggle/SelectionItem/ExpandCollapse)".into())
}

fn set_value_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    key: &str,
    text: &str,
    policy_cfg: &PolicyConfig,
) -> Result<String, String> {
    let hwnd = verify_target_allowed(hwnd_raw, policy_cfg)?;
    let el = find_element_by_key(automation, hwnd, key)?;
    ensure_not_password(&el)?;

    // Native Win32 Edit / RichEdit* controls can internally steal focus when driven through
    // Windows' UIA ValuePattern proxy. Send WM_SETTEXT directly with a bounded timeout instead.
    if let Ok(ctrl_hwnd) = unsafe { el.CurrentNativeWindowHandle() } {
        if !ctrl_hwnd.is_invalid() {
            let class = window_class(ctrl_hwnd);
            if is_win32_edit_class(&class) {
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let mut sm_result: usize = 0;
                let res = unsafe {
                    SendMessageTimeoutW(
                        ctrl_hwnd,
                        WM_SETTEXT,
                        WPARAM(0),
                        LPARAM(wide.as_ptr() as isize),
                        SMTO_ABORTIFHUNG,
                        2_000,
                        Some(&mut sm_result),
                    )
                };
                if res.0 == 0 {
                    return Err(format!("SendMessageTimeoutW(WM_SETTEXT) failed on {class}"));
                }
                return Ok("set via WM_SETTEXT".into());
            }
        }
    }

    let pattern: IUIAutomationValuePattern = unsafe { el.GetCurrentPatternAs(UIA_ValuePatternId) }
        .map_err(|_| "element does not support UIA ValuePattern".to_string())?;
    let val = BSTR::from(text);
    unsafe { pattern.SetValue(&val) }.map_err(|e| format!("ValuePattern::SetValue failed: {e}"))?;
    Ok("set via ValuePattern".into())
}

fn scroll_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    key: &str,
    direction: Direction,
    policy_cfg: &PolicyConfig,
) -> Result<String, String> {
    let hwnd = verify_target_allowed(hwnd_raw, policy_cfg)?;
    let el = find_element_by_key(automation, hwnd, key)?;

    let pattern: IUIAutomationScrollPattern =
        unsafe { el.GetCurrentPatternAs(UIA_ScrollPatternId) }
            .map_err(|_| "element does not support UIA ScrollPattern".to_string())?;
    let (h_amt, v_amt) = match direction {
        Direction::Up => (ScrollAmount_NoAmount, ScrollAmount_LargeDecrement),
        Direction::Down => (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement),
        Direction::Left => (ScrollAmount_LargeDecrement, ScrollAmount_NoAmount),
        Direction::Right => (ScrollAmount_LargeIncrement, ScrollAmount_NoAmount),
    };
    unsafe { pattern.Scroll(h_amt, v_amt) }
        .map_err(|e| format!("ScrollPattern::Scroll failed: {e}"))?;
    Ok("scrolled via ScrollPattern".into())
}

fn focus_element_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    key: &str,
    policy_cfg: &PolicyConfig,
) -> Result<(), String> {
    let hwnd = verify_target_allowed(hwnd_raw, policy_cfg)?;
    let el = find_element_by_key(automation, hwnd, key)?;
    ensure_not_password(&el)?;
    unsafe { el.SetFocus() }.map_err(|e| format!("UIA SetFocus failed: {e}"))
}

fn read_value_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    key: &str,
    policy_cfg: &PolicyConfig,
) -> Result<Option<String>, String> {
    let hwnd = verify_target_allowed(hwnd_raw, policy_cfg)?;
    let el = find_element_by_key(automation, hwnd, key)?;
    ensure_not_password(&el)?;
    let mut val = read_cached_value_pattern(&el);
    let value_empty = val.as_deref().is_none_or(|v| v.trim().is_empty());
    if value_empty {
        val = read_element_text_pattern(&el, MAX_VALUE_CHARS);
    }
    Ok(val)
}

fn hit_test_on_mta_thread(
    automation: &IUIAutomation,
    hwnd_raw: isize,
    target_key: &str,
    x: i32,
    y: i32,
    policy_cfg: &PolicyConfig,
) -> Result<bool, String> {
    let target_hwnd = verify_target_allowed(hwnd_raw, policy_cfg)?;
    let pt = POINT { x, y };

    // Fast Win32 check: make sure another process's window is not covering the point.
    let win_at_pt = unsafe { WindowFromPoint(pt) };
    if win_at_pt.is_invalid() {
        return Ok(false);
    }
    let root_at_pt = unsafe { GetAncestor(win_at_pt, GA_ROOT) };
    let actual_root = if !root_at_pt.is_invalid() {
        root_at_pt
    } else {
        win_at_pt
    };
    let same_root_or_owned = if actual_root == target_hwnd {
        true
    } else {
        let target_pid = window_pid(target_hwnd);
        let actual_pid = window_pid(actual_root);
        target_pid != 0 && actual_pid == target_pid
    };
    if !evaluate_hit_test(same_root_or_owned, true, false, false) {
        return Ok(false);
    }

    if target_key.is_empty() || target_key.starts_with("noid-") {
        return Ok(false);
    }

    // Walk up from ElementFromPoint along ControlViewWalker (target or descendant),
    // and also allow ancestor OR overlapping rect strictly inside the same target window
    // so Chromium nested ARIA combobox/edit/text controls never false-positive as "covered".
    let hit = unsafe { automation.ElementFromPoint(pt) }
        .map_err(|e| format!("ElementFromPoint failed: {e}"))?;
    let walker = unsafe { automation.ControlViewWalker() }
        .map_err(|e| format!("ControlViewWalker failed: {e}"))?;

    let mut is_target_or_descendant = false;
    let mut current = Some(hit.clone());
    for _ in 0..32 {
        let Some(node) = current.take() else {
            break;
        };
        let key = cached_runtime_id_key(&node, 0);
        if key == target_key {
            is_target_or_descendant = true;
            break;
        }
        current = unsafe { walker.GetParentElement(&node) }.ok();
    }
    if evaluate_hit_test(same_root_or_owned, is_target_or_descendant, false, false) {
        return Ok(true);
    }

    let hit_key = cached_runtime_id_key(&hit, 0);
    let mut is_ancestor_of_target = false;
    let mut overlaps_in_same_window = false;
    if let Ok(target_el) = find_element_by_key(automation, target_hwnd, target_key) {
        let mut cur_t = unsafe { walker.GetParentElement(&target_el) }.ok();
        for _ in 0..32 {
            let Some(node) = cur_t.take() else {
                break;
            };
            if cached_runtime_id_key(&node, 0) == hit_key {
                is_ancestor_of_target = true;
                break;
            }
            cur_t = unsafe { walker.GetParentElement(&node) }.ok();
        }
        if !is_ancestor_of_target {
            if let (Ok(hit_r), Ok(tgt_r)) = (
                unsafe { hit.CurrentBoundingRectangle() }.map(rect_from_win32),
                unsafe { target_el.CurrentBoundingRectangle() }.map(rect_from_win32),
            ) {
                overlaps_in_same_window = intersect_rects(&hit_r, &tgt_r).is_some();
            }
        }
    }

    Ok(evaluate_hit_test(
        same_root_or_owned,
        is_target_or_descendant,
        is_ancestor_of_target,
        overlaps_in_same_window,
    ))
}

enum WorkerRequest {
    Observe {
        hwnd: isize,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<Snapshot, String>>,
    },
    Invoke {
        hwnd: isize,
        key: String,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<String, String>>,
    },
    SetValue {
        hwnd: isize,
        key: String,
        text: String,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<String, String>>,
    },
    Scroll {
        hwnd: isize,
        key: String,
        direction: Direction,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<String, String>>,
    },
    FocusElement {
        hwnd: isize,
        key: String,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<(), String>>,
    },
    HitTest {
        hwnd: isize,
        key: String,
        x: i32,
        y: i32,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<bool, String>>,
    },
    FocusedKey {
        hwnd: isize,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<Option<String>, String>>,
    },
    ReadValue {
        hwnd: isize,
        key: String,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<Option<String>, String>>,
    },
}

fn spawn_worker() -> mpsc::Sender<WorkerRequest> {
    let (tx, rx) = mpsc::channel::<WorkerRequest>();
    let _ = thread::Builder::new()
        .name("ovr1d3-uia-mta".into())
        .spawn(move || {
            enable_per_monitor_dpi_aware();
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let _com_guard = ComGuard(hr.is_ok());

            let automation: Result<IUIAutomation, String> =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL) }
                    .map_err(|e| format!("CoCreateInstance(CUIAutomation) failed: {e}"));

            while let Ok(req) = rx.recv() {
                match req {
                    WorkerRequest::Observe {
                        hwnd,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => observe_on_mta_thread(uia, hwnd, &policy_cfg),
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                    WorkerRequest::Invoke {
                        hwnd,
                        key,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => invoke_on_mta_thread(uia, hwnd, &key, &policy_cfg),
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                    WorkerRequest::SetValue {
                        hwnd,
                        key,
                        text,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => set_value_on_mta_thread(uia, hwnd, &key, &text, &policy_cfg),
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                    WorkerRequest::Scroll {
                        hwnd,
                        key,
                        direction,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => {
                                scroll_on_mta_thread(uia, hwnd, &key, direction, &policy_cfg)
                            }
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                    WorkerRequest::FocusElement {
                        hwnd,
                        key,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => focus_element_on_mta_thread(uia, hwnd, &key, &policy_cfg),
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                    WorkerRequest::HitTest {
                        hwnd,
                        key,
                        x,
                        y,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => hit_test_on_mta_thread(uia, hwnd, &key, x, y, &policy_cfg),
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                    WorkerRequest::FocusedKey {
                        hwnd,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => focused_element_key_on_mta_thread(uia, hwnd, &policy_cfg),
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                    WorkerRequest::ReadValue {
                        hwnd,
                        key,
                        blocked_apps,
                        blocked_title_words,
                        reply,
                    } => {
                        let policy_cfg = PolicyConfig {
                            blocked_apps,
                            blocked_title_words,
                        };
                        let res = match &automation {
                            Ok(uia) => read_value_on_mta_thread(uia, hwnd, &key, &policy_cfg),
                            Err(err) => Err(err.clone()),
                        };
                        let _ = reply.send(res);
                    }
                }
            }
        });
    tx
}

/// Manages a dedicated COM MTA UIA thread with strict 3-second timeouts.
/// On timeout, the wedged thread is abandoned and replaced on the next request.
pub struct UiaWorker {
    tx: Option<mpsc::Sender<WorkerRequest>>,
    timeout: Duration,
}

impl Default for UiaWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl UiaWorker {
    pub fn new() -> Self {
        enable_per_monitor_dpi_aware();
        Self {
            tx: None,
            timeout: Duration::from_millis(UIA_TIMEOUT_MS),
        }
    }

    fn send_and_wait<T>(
        &mut self,
        label: &str,
        make_req: impl Fn(mpsc::Sender<Result<T, String>>) -> WorkerRequest,
    ) -> Result<T, UiaError> {
        let tx = self.tx.get_or_insert_with(spawn_worker).clone();
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx.send(make_req(reply_tx)).is_err() {
            // Worker exited unexpectedly before accepting the request; respawn once.
            let fresh = spawn_worker();
            let (retry_tx, retry_rx) = mpsc::channel();
            fresh
                .send(make_req(retry_tx))
                .map_err(|_| UiaError::Failed("UIA worker thread failed to start".into()))?;
            self.tx = Some(fresh);
            return self.wait_reply_typed(label, retry_rx);
        }
        self.wait_reply_typed(label, reply_rx)
    }

    fn wait_reply_typed<T>(
        &mut self,
        label: &str,
        reply_rx: mpsc::Receiver<Result<T, String>>,
    ) -> Result<T, UiaError> {
        match reply_rx.recv_timeout(self.timeout) {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(err)) => Err(UiaError::Failed(err)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Abandon the wedged worker thread (do NOT join); next call spawns a fresh MTA thread.
                self.tx = None;
                Err(UiaError::Timeout(format!(
                    "UIA {label} timed out after {} ms; abandoned wedged worker thread",
                    self.timeout.as_millis()
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.tx = None;
                Err(UiaError::Failed(
                    "UIA worker thread terminated unexpectedly".into(),
                ))
            }
        }
    }

    pub fn observe(&mut self, hwnd: isize, policy_cfg: &PolicyConfig) -> Result<Snapshot, String> {
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("observe", |reply| WorkerRequest::Observe {
            hwnd,
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
        .map_err(UiaError::into_message)
    }

    pub fn invoke(
        &mut self,
        hwnd: isize,
        key: &str,
        policy_cfg: &PolicyConfig,
    ) -> Result<String, UiaError> {
        let key_s = key.to_string();
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("invoke", |reply| WorkerRequest::Invoke {
            hwnd,
            key: key_s.clone(),
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
    }

    pub fn set_value(
        &mut self,
        hwnd: isize,
        key: &str,
        text: &str,
        policy_cfg: &PolicyConfig,
    ) -> Result<String, UiaError> {
        let key_s = key.to_string();
        let text_s = text.to_string();
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("set_value", |reply| WorkerRequest::SetValue {
            hwnd,
            key: key_s.clone(),
            text: text_s.clone(),
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
    }

    pub fn scroll(
        &mut self,
        hwnd: isize,
        key: &str,
        direction: Direction,
        policy_cfg: &PolicyConfig,
    ) -> Result<String, UiaError> {
        let key_s = key.to_string();
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("scroll", |reply| WorkerRequest::Scroll {
            hwnd,
            key: key_s.clone(),
            direction,
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
    }

    pub fn focus_element(
        &mut self,
        hwnd: isize,
        key: &str,
        policy_cfg: &PolicyConfig,
    ) -> Result<(), UiaError> {
        let key_s = key.to_string();
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("focus_element", |reply| WorkerRequest::FocusElement {
            hwnd,
            key: key_s.clone(),
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
    }

    pub fn hit_test(
        &mut self,
        hwnd: isize,
        key: &str,
        x: i32,
        y: i32,
        policy_cfg: &PolicyConfig,
    ) -> Result<bool, UiaError> {
        let key_s = key.to_string();
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("hit_test", |reply| WorkerRequest::HitTest {
            hwnd,
            key: key_s.clone(),
            x,
            y,
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
    }

    pub fn focused_element_key(
        &mut self,
        hwnd: isize,
        policy_cfg: &PolicyConfig,
    ) -> Result<Option<String>, UiaError> {
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("focused_element_key", |reply| WorkerRequest::FocusedKey {
            hwnd,
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
    }

    pub fn read_value(
        &mut self,
        hwnd: isize,
        key: &str,
        policy_cfg: &PolicyConfig,
    ) -> Result<Option<String>, UiaError> {
        let key_s = key.to_string();
        let apps = policy_cfg.blocked_apps.clone();
        let words = policy_cfg.blocked_title_words.clone();
        self.send_and_wait("read_value", |reply| WorkerRequest::ReadValue {
            hwnd,
            key: key_s.clone(),
            blocked_apps: apps.clone(),
            blocked_title_words: words.clone(),
            reply,
        })
    }
}

//! Dedicated COM MTA UI Automation worker thread (Windows only).
//!
//! All UIA calls run on a dedicated MTA thread, never the Tauri UI thread, with a
//! strict 3-second timeout per call. On timeout, the caller receives an error, the
//! wedged worker thread is abandoned (never joined), and a fresh worker thread is
//! spawned on the next call.

use crate::model::{
    control_type_to_role, finalize_snapshot, is_window_blocked, should_keep_element, WindowInfo,
    MAX_ELEMENTS, MAX_WALK_NODES, UIA_TIMEOUT_MS,
};
use exec_core::policy::Config as PolicyConfig;
use exec_core::types::{Element, Rect, Snapshot};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{mpsc, Once};
use std::thread;
use std::time::Duration;
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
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
    GetCurrentProcessId, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VT_ARRAY, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationValuePattern, TreeScope_Children, TreeScope_Element,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_NamePropertyId,
    UIA_RuntimeIdPropertyId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow,
    GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    SetForegroundWindow, SetWindowDisplayAffinity, ShowWindow, GA_ROOT, GWL_EXSTYLE, GW_OWNER,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE,
    WDA_EXCLUDEFROMCAPTURE, WS_EX_TOOLWINDOW,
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

    let own_window = pid == own_pid;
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
    for (idx, hwnd_raw) in hwnds.into_iter().enumerate() {
        result.push(window_info_for_hwnd(hwnd_raw, (idx + 1) as u32));
    }
    Ok(result)
}

/// Pick the active foreground root window, skipping 0VR1D3's own windows.
/// Falls back to the topmost non-own visible window when 0VR1D3's CommandBar/Orb has focus.
pub fn pick_target_hwnd(current_target: Option<isize>) -> Result<isize, String> {
    ensure_desktop_accessible()?;
    let own_pid = unsafe { GetCurrentProcessId() };
    let fg_raw = unsafe { GetForegroundWindow() };

    if !fg_raw.is_invalid() {
        let root = unsafe { GetAncestor(fg_raw, GA_ROOT) };
        let candidate = if !root.is_invalid() { root } else { fg_raw };
        let cand_pid = window_pid(candidate);

        if cand_pid != 0 && cand_pid != own_pid {
            // Track initial target, or switch when a new dialog/window from the same app opens.
            if let Some(prev_raw) = current_target {
                if is_valid_window(prev_raw) {
                    if candidate.0 as isize == prev_raw {
                        return Ok(prev_raw);
                    }
                    let prev_info = window_info_for_hwnd(prev_raw, 1);
                    let cand_info = window_info_for_hwnd(candidate.0 as isize, 1);
                    if cand_info.pid == prev_info.pid {
                        return Ok(candidate.0 as isize);
                    }
                    // Keep existing task target even if the user glanced elsewhere temporarily.
                    return Ok(prev_raw);
                }
            }
            return Ok(candidate.0 as isize);
        }
    }

    // 0VR1D3's own window has focus (or no foreground window): keep existing valid target.
    if let Some(prev_raw) = current_target {
        if is_valid_window(prev_raw) {
            return Ok(prev_raw);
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

/// Bring `hwnd_raw` to the foreground (restoring if minimized).
pub fn focus_hwnd(hwnd_raw: isize) -> Result<(), String> {
    ensure_desktop_accessible()?;
    if !is_valid_window(hwnd_raw) {
        return Err("target window is no longer open".into());
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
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

/// Perform a breadth-first UIA ControlView walk rooted at `hwnd_raw` using batch caching
/// (`IUIAutomationCacheRequest` + `FindAllBuildCache`) to minimize cross-process COM RPCs.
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
    let cache_req = create_observe_cache_request(automation)?;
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
        if snap.elements.len() >= MAX_ELEMENTS || visited >= MAX_WALK_NODES {
            break;
        }
        visited += 1;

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

        let mut is_modal_or_menu = false;
        if rect.w > 0 && rect.h > 0 && visited > 1 {
            let ct_id = unsafe { node.CachedControlType() }
                .or_else(|_| unsafe { node.CurrentControlType() })
                .map(|c| c.0)
                .unwrap_or(0);
            is_modal_or_menu = matches!(ct_id, 50009 | 50032); // UIA Menu / Window (dialog/popup)
            let role = control_type_to_role(ct_id);
            let is_password_res = unsafe { node.CachedIsPassword() }
                .or_else(|_| unsafe { node.CurrentIsPassword() })
                .map(BOOL::as_bool);
            let is_password = is_password_res.unwrap_or(false);
            // Fail closed: never read value if `is_password` is true OR could not be determined.
            let password_unknown = is_password_res.is_err();
            let name = unsafe { node.CachedName() }
                .or_else(|_| unsafe { node.CurrentName() })
                .map(|b| String::from_utf16_lossy(&b))
                .unwrap_or_default();
            // Never read the value of a password field, even from the local cache.
            let value = if is_password || password_unknown {
                None
            } else if matches!(role, "edit" | "combobox" | "document" | "text" | "spinner") {
                read_cached_value_pattern(&node)
            } else {
                None
            };

            if should_keep_element(role, &name, value.as_deref(), is_password) {
                let enabled = unsafe { node.CachedIsEnabled() }
                    .or_else(|_| unsafe { node.CurrentIsEnabled() })
                    .map(BOOL::as_bool)
                    .unwrap_or(true);
                let next_id = (snap.elements.len() + 1) as u32;
                let key = cached_runtime_id_key(&node, next_id);
                snap.elements.push(Element {
                    id: next_id,
                    key,
                    role: role.to_string(),
                    name,
                    value,
                    enabled,
                    is_password,
                    rect,
                });
            }
        }

        if snap.elements.len() >= MAX_ELEMENTS {
            break;
        }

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

    Ok(finalize_snapshot(snap))
}

enum WorkerRequest {
    Observe {
        hwnd: isize,
        blocked_apps: Vec<String>,
        blocked_title_words: Vec<String>,
        reply: mpsc::Sender<Result<Snapshot, String>>,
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

    pub fn observe(&mut self, hwnd: isize, policy_cfg: &PolicyConfig) -> Result<Snapshot, String> {
        let tx = self.tx.get_or_insert_with(spawn_worker).clone();
        let (reply_tx, reply_rx) = mpsc::channel();
        let req = WorkerRequest::Observe {
            hwnd,
            blocked_apps: policy_cfg.blocked_apps.clone(),
            blocked_title_words: policy_cfg.blocked_title_words.clone(),
            reply: reply_tx,
        };

        if tx.send(req).is_err() {
            // Worker exited unexpectedly; respawn once for this dead-channel case.
            let fresh = spawn_worker();
            let (retry_tx, retry_rx) = mpsc::channel();
            fresh
                .send(WorkerRequest::Observe {
                    hwnd,
                    blocked_apps: policy_cfg.blocked_apps.clone(),
                    blocked_title_words: policy_cfg.blocked_title_words.clone(),
                    reply: retry_tx,
                })
                .map_err(|_| "UIA worker thread failed to start".to_string())?;
            self.tx = Some(fresh);
            return self.wait_reply(retry_rx);
        }

        self.wait_reply(reply_rx)
    }

    fn wait_reply(
        &mut self,
        reply_rx: mpsc::Receiver<Result<Snapshot, String>>,
    ) -> Result<Snapshot, String> {
        match reply_rx.recv_timeout(self.timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Abandon the wedged worker thread (do NOT join); next call spawns a fresh MTA thread.
                self.tx = None;
                Err(format!(
                    "UIA observe timed out after {} ms; abandoned wedged worker thread",
                    self.timeout.as_millis()
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.tx = None;
                Err("UIA worker thread terminated unexpectedly".into())
            }
        }
    }
}

//! Safe Windows Start Menu discovery, `open_app`, and `open_url` helpers (Spec M4).
//!
//! Never executes raw strings, command-line arguments, `cmd.exe`, `powershell.exe`,
//! or `CreateProcess`. Only launches discovered Start Menu `.lnk` shortcuts,
//! `FOLDERID_AppsFolder` AppUserModelIDs, or policy-approved `http://`/`https://` URLs.

use crate::input_math::{
    is_safe_aumid, is_safe_http_url, match_start_menu_app, StartMenuApp, StartMenuTarget,
};
use std::collections::HashSet;
use std::ffi::c_void;
use std::path::Path;
use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_CommonPrograms, FOLDERID_Programs,
    IEnumShellItems, IShellItem, SHGetKnownFolderItem, SHGetKnownFolderPath, ShellExecuteW,
    KF_FLAG_DEFAULT, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

struct CoTaskMemGuard(*mut c_void);
impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0));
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

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pwstr_to_string_free(pw: PWSTR) -> Option<String> {
    if pw.0.is_null() {
        return None;
    }
    let _guard = CoTaskMemGuard(pw.0.cast());
    unsafe { pw.to_string().ok() }
}

fn known_folder_path(folder_id: &GUID) -> Option<String> {
    let pw = unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) }.ok()?;
    pwstr_to_string_free(pw)
}

fn walk_lnk_dir(dir: &Path, depth: usize, out: &mut Vec<StartMenuApp>, seen: &mut HashSet<String>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_lnk_dir(&path, depth + 1, out, seen);
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lnk"))
            .unwrap_or(false);
        if !is_lnk {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(full) = path.to_str() else {
            continue;
        };
        let name = stem.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let key = name.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(StartMenuApp {
                name,
                target: StartMenuTarget::ShortcutPath(full.to_string()),
            });
        }
    }
}

fn collect_apps_folder(out: &mut Vec<StartMenuApp>, seen: &mut HashSet<String>) {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _com_guard = ComGuard(hr.is_ok());

    let Ok(folder): windows::core::Result<IShellItem> =
        (unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) })
    else {
        return;
    };
    let Ok(enum_items): windows::core::Result<IEnumShellItems> =
        (unsafe { folder.BindToHandler(None, &BHID_EnumItems) })
    else {
        return;
    };

    let mut batch: [Option<IShellItem>; 1] = [None];
    for _ in 0..1024 {
        let mut fetched: u32 = 0;
        let res = unsafe { enum_items.Next(&mut batch, Some(&mut fetched)) };
        if res.is_err() || fetched == 0 {
            break;
        }
        let Some(item) = batch[0].take() else {
            continue;
        };
        let display = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }
            .ok()
            .and_then(pwstr_to_string_free);
        let parsing = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }
            .ok()
            .and_then(pwstr_to_string_free);

        if let (Some(name), Some(aumid)) = (display, parsing) {
            let trimmed = name.trim();
            let aumid_trimmed = aumid.trim();
            if !trimmed.is_empty() && is_safe_aumid(aumid_trimmed) {
                let key = trimmed.to_ascii_lowercase();
                if seen.insert(key) {
                    out.push(StartMenuApp {
                        name: trimmed.to_string(),
                        target: StartMenuTarget::AppUserModelId(aumid_trimmed.to_string()),
                    });
                }
            }
        }
    }
}

/// Enumerate installed Start Menu applications (`.lnk` shortcuts in ProgramData/AppData
/// plus Store/UWP AppUserModelIDs from `FOLDERID_AppsFolder`).
pub fn enumerate_start_menu_apps() -> Vec<StartMenuApp> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    // Prefer AppsFolder first so Windows 11 Store apps (Notepad, Paint, Calculator) resolve cleanly.
    collect_apps_folder(&mut apps, &mut seen);

    for folder_id in [&FOLDERID_CommonPrograms, &FOLDERID_Programs] {
        if let Some(path) = known_folder_path(folder_id) {
            walk_lnk_dir(Path::new(&path), 0, &mut apps, &mut seen);
        }
    }

    apps
}

fn shell_execute_open(target: &str) -> Result<(), String> {
    if target.contains('\0') {
        return Err("target contains null byte".into());
    }
    let wide = to_wide_z(target);
    let hinst = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = hinst.0 as isize;
    if code <= 32 {
        return Err(format!("ShellExecuteW failed with code {code}"));
    }
    Ok(())
}

/// Match `query` safely against installed Start Menu apps and launch with ZERO arguments.
pub fn open_app_by_name(query: &str) -> Result<String, String> {
    let apps = enumerate_start_menu_apps();
    let matched = match_start_menu_app(query, &apps)?;
    match &matched.target {
        StartMenuTarget::ShortcutPath(path) => {
            if !Path::new(path).exists() {
                return Err(format!("shortcut no longer exists: {}", matched.name));
            }
            shell_execute_open(path)?;
        }
        StartMenuTarget::AppUserModelId(aumid) => {
            if !is_safe_aumid(aumid) {
                return Err("refused unsafe AppUserModelID".into());
            }
            let uri = format!("shell:AppsFolder\\{aumid}");
            shell_execute_open(&uri)?;
        }
    }
    Ok(matched.name.clone())
}

/// Open an `http://` or `https://` URL via `ShellExecuteW` (called only after policy approval).
pub fn open_http_url(url: &str) -> Result<(), String> {
    if !is_safe_http_url(url) {
        return Err("only clean http:// or https:// URLs can be opened".into());
    }
    shell_execute_open(url.trim())
}

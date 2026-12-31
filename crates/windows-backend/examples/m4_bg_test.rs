//! Standalone Spec M4 verification binary for Windows (`Background` UIA actions).
//!
//! Runs against an already-running `safety_test_app.exe` window:
//! 1. Finds `safety_test_app.exe` and reads its edit control (never steals focus).
//! 2. Gives you 5 seconds to click into Notepad (or another app) and keep typing.
//! 3. Immediately AFTER the countdown (right before `perform()`), samples foreground
//!    HWND and cursor position, verifies another window is focused, and calls `SetText`
//!    via UIA `ValuePattern` in `Mode::Background`.
//! 4. Verifies text updated, foreground HWND stayed identical (and != target), and mouse
//!    position stayed identical strictly across `perform()`.

#[cfg(windows)]
mod win {
    use exec_core::engine::Backend;
    use exec_core::types::{Action, Mode, Outcome};
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Duration;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};
    use windows_backend::{
        describe_window_hwnd, enable_per_monitor_dpi_aware, list_desktop_windows, WindowsBackend,
    };

    fn cursor_pos() -> Option<(i32, i32)> {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt) }.ok().map(|()| (pt.x, pt.y))
    }

    pub fn run() {
        enable_per_monitor_dpi_aware();
        println!("=== 0VR1D3 M4 Background UIA Verification ===");

        let windows = match list_desktop_windows() {
            Ok(w) => w,
            Err(e) => {
                eprintln!("ERROR: cannot enumerate windows: {e}");
                std::process::exit(1);
            }
        };

        let Some(target) = windows
            .iter()
            .find(|w| w.title.contains("Safety Test App") || w.app.contains("safety_test_app"))
        else {
            eprintln!("ERROR: safety_test_app.exe is not running.");
            eprintln!("Start safety_test_app.exe first, then re-run m4_bg_test.exe.");
            std::process::exit(1);
        };

        let target_hwnd = target.hwnd;
        println!(
            "Target locked: \"{}\" ({}) HWND={target_hwnd:#x}",
            target.title, target.app
        );

        let mut backend = WindowsBackend::new();
        backend.set_target_hwnd(target_hwnd);
        let cancel = AtomicBool::new(false);

        let snap = match backend.observe() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("FAIL: initial observe() failed: {e}");
                std::process::exit(1);
            }
        };

        let Some(edit) = snap
            .elements
            .iter()
            .find(|e| e.role == "edit" && !e.is_password)
        else {
            eprintln!("FAIL: no non-password edit control found in safety_test_app.");
            for e in &snap.elements {
                eprintln!("  [{}] {} {:?} pw={}", e.id, e.role, e.name, e.is_password);
            }
            std::process::exit(1);
        };

        println!("Click into Notepad (or another window) and keep typing.");
        println!("Once the countdown reaches 0, keep your hands OFF the mouse.");
        for sec in (1..=5).rev() {
            println!("  Running Background SetText in {sec}s...");
            thread::sleep(Duration::from_secs(1));
        }

        // Sample strictly around the Background perform() call (AFTER the countdown).
        let fg_before = unsafe { GetForegroundWindow() }.0 as isize;
        let cur_before = cursor_pos();

        let marker = "0VR1D3 Background UIA OK — zero focus theft";
        let action = Action::SetText {
            element: edit.id,
            text: marker.into(),
        };
        let outcome = backend.perform(&action, &snap, Mode::Background, &cancel);

        let fg_after = unsafe { GetForegroundWindow() }.0 as isize;
        let cur_after = cursor_pos();
        println!("Action outcome: {outcome:?}");

        let after_snap = match backend.observe() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("FAIL: post-action observe() failed: {e}");
                std::process::exit(1);
            }
        };
        let observed_val = after_snap
            .elements
            .iter()
            .find(|e| e.key == edit.key)
            .and_then(|e| e.value.clone())
            .unwrap_or_default();

        let text_ok = observed_val == marker && !matches!(outcome, Outcome::Failed(_));
        let other_app_focused = fg_before != 0 && fg_before != target_hwnd;
        let focus_ok = other_app_focused && fg_after == fg_before && fg_after != target_hwnd;
        let mouse_ok = cur_before.is_some() && cur_before == cur_after;

        println!(
            "Other app focus: {} (fg_before={fg_before:#x}, target={target_hwnd:#x})",
            if other_app_focused { "PASS" } else { "FAIL" }
        );
        println!(
            "Text updated:    {} ({observed_val:?})",
            if text_ok { "PASS" } else { "FAIL" }
        );
        println!(
            "No focus theft:  {} (before={fg_before:#x}, after={fg_after:#x})",
            if focus_ok { "PASS" } else { "FAIL" }
        );
        if fg_before != fg_after {
            println!("  fg_before detail: {}", describe_window_hwnd(fg_before));
            println!("  fg_after  detail: {}", describe_window_hwnd(fg_after));
        }
        println!(
            "No mouse move:   {} (before={cur_before:?}, after={cur_after:?})",
            if mouse_ok { "PASS" } else { "FAIL" }
        );

        if text_ok && focus_ok && mouse_ok {
            println!("\nM4 BACKGROUND TEST: PASS");
        } else {
            println!("\nM4 BACKGROUND TEST: FAIL");
            std::process::exit(1);
        }
    }
}

fn main() {
    #[cfg(windows)]
    win::run();
    #[cfg(not(windows))]
    println!("m4_bg_test is a Windows-only test utility.");
}

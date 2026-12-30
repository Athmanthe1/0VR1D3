//! Standalone Spec M4 verification binary for Windows (`Background` UIA actions).
//!
//! Launches a test against an already-running `safety_test_app.exe` window:
//! 1. Finds `safety_test_app.exe` (never steals focus).
//! 2. Gives you 5 seconds to click into Notepad (or another app) and type continuously.
//! 3. Fills the test app's Message text box via UIA `ValuePattern` in `Mode::Background`.
//! 4. Verifies that the text changed, the mouse did NOT move, and focus was NOT stolen.

#[cfg(windows)]
mod win {
    use exec_core::engine::Backend;
    use exec_core::types::{Action, Mode, Outcome};
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Duration;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};
    use windows_backend::{enable_per_monitor_dpi_aware, list_desktop_windows, WindowsBackend};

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

        println!(
            "Target locked: \"{}\" ({}) HWND={:#x}",
            target.title, target.app, target.hwnd
        );
        println!("Click into Notepad (or another window) and start typing now.");
        for sec in (1..=5).rev() {
            println!("  Running Background SetText in {sec}s...");
            thread::sleep(Duration::from_secs(1));
        }

        let fg_before = unsafe { GetForegroundWindow() }.0 as isize;
        let cur_before = cursor_pos();

        let mut backend = WindowsBackend::new();
        backend.set_target_hwnd(target.hwnd);
        let cancel = AtomicBool::new(false);

        let snap = match backend.observe() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("FAIL: observe() failed: {e}");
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

        let marker = "0VR1D3 Background UIA OK — zero focus theft";
        let action = Action::SetText {
            element: edit.id,
            text: marker.into(),
        };
        let outcome = backend.perform(&action, &snap, Mode::Background, &cancel);
        println!("Action outcome: {outcome:?}");

        let fg_after = unsafe { GetForegroundWindow() }.0 as isize;
        let cur_after = cursor_pos();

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
        let focus_ok = fg_before == fg_after;
        let mouse_ok = cur_before == cur_after;

        println!(
            "Text updated:    {} ({observed_val:?})",
            if text_ok { "PASS" } else { "FAIL" }
        );
        println!(
            "No focus theft:  {} (before={fg_before:#x}, after={fg_after:#x})",
            if focus_ok { "PASS" } else { "FAIL" }
        );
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

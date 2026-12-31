//! Standalone Spec M5 verification binary for Windows (`Drive` mode `SendInput`).
//!
//! 1. Focuses Notepad, writes a unique line with paced chunked Unicode input, and saves
//!    to a temp file 5 times (polling disk for Notepad's asynchronous flush).
//! 2. Runs a mid-typing pause/stop stress test: types a long chunked string and prompts
//!    you to press `Esc ×2` mid-typing, verifying cancellation and zero stuck modifier keys.

#[cfg(windows)]
mod win {
    use exec_core::engine::Backend;
    use exec_core::types::{Action, Mode};
    use std::fs;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
        VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    };
    use windows_backend::{
        enable_per_monitor_dpi_aware, global_safety, input_drive, start_input_hooks,
        wait_until_start_keys_released, WindowsBackend, EDIT_CLEAR_SETTLE_MS,
    };

    const DISK_FLUSH_TIMEOUT: Duration = Duration::from_millis(2_500);
    const DISK_POLL_INTERVAL: Duration = Duration::from_millis(100);

    fn wait_enter(prompt: &str) {
        print!("{prompt}");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
    }

    fn stuck_modifiers() -> Vec<&'static str> {
        let checks = [
            ("VK_CONTROL", VK_CONTROL),
            ("VK_LCONTROL", VK_LCONTROL),
            ("VK_RCONTROL", VK_RCONTROL),
            ("VK_MENU", VK_MENU),
            ("VK_LMENU", VK_LMENU),
            ("VK_RMENU", VK_RMENU),
            ("VK_SHIFT", VK_SHIFT),
            ("VK_LSHIFT", VK_LSHIFT),
            ("VK_RSHIFT", VK_RSHIFT),
            ("VK_LWIN", VK_LWIN),
            ("VK_RWIN", VK_RWIN),
        ];
        checks
            .iter()
            .filter(|(_, vk)| (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000) != 0)
            .map(|(name, _)| *name)
            .collect()
    }

    fn poll_file_until_matches(path: &Path, expected: &str) -> (bool, String) {
        let deadline = Instant::now() + DISK_FLUSH_TIMEOUT;
        let mut last = String::new();
        while Instant::now() < deadline {
            if let Ok(raw) = fs::read_to_string(path) {
                let normalized = raw.trim_end_matches(['\r', '\n']);
                if normalized == expected {
                    return (true, normalized.to_string());
                }
                last = normalized.to_string();
            }
            thread::sleep(DISK_POLL_INTERVAL);
        }
        (false, last)
    }

    pub fn run() {
        enable_per_monitor_dpi_aware();
        let _hooks = match start_input_hooks() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("ERROR: failed to install hooks: {e}");
                std::process::exit(1);
            }
        };

        println!("=== 0VR1D3 M5 Drive SendInput Verification ===");
        let dir: PathBuf = std::env::temp_dir().join("ovr1d3-m5-test");
        let _ = fs::create_dir_all(&dir);
        let file_path = dir.join("drive_test.txt");
        let _ = fs::write(&file_path, "");
        println!("Temp file: {}", file_path.display());
        println!(
            "Please open that file in Notepad first (so Ctrl+S saves directly without Save As dialog),"
        );
        println!("or run `notepad.exe \"{}\"`.", file_path.display());
        wait_enter("Press Enter when Notepad is open with that file visible... ");
        thread::sleep(Duration::from_millis(250));

        let mut backend = WindowsBackend::new();
        let windows = backend.list_windows().unwrap_or_default();
        let Some(notepad) = windows
            .iter()
            .find(|w| w.app == "notepad.exe" || w.title.to_ascii_lowercase().contains("notepad"))
            .cloned()
        else {
            eprintln!("ERROR: Notepad window not found.");
            std::process::exit(1);
        };
        let hwnd = notepad.hwnd;
        let _ = backend.focus_window(notepad.index);
        thread::sleep(Duration::from_millis(400));

        let mut passed = 0u32;
        for i in 1..=5 {
            wait_until_start_keys_released();
            global_safety().start_new_task(true);
            let cancel = global_safety().cancel_flag();
            let _ = backend.focus_window(notepad.index);
            thread::sleep(Duration::from_millis(200));

            if let Err(e) = input_drive::ensure_foreground_target(hwnd) {
                eprintln!("Run {i}/5: FAIL (Notepad not foreground: {e})");
                continue;
            }

            // Click center of the editor area on the first iteration so keyboard focus is
            // guaranteed inside RichEditD2DPT even after switching from PowerShell.
            if i == 1 {
                if let Ok(snap) = backend.observe() {
                    if let Some(editor) = snap
                        .elements
                        .iter()
                        .find(|e| (e.role == "document" || e.role == "edit") && !e.is_password)
                    {
                        if editor.rect.w > 0 && editor.rect.h > 0 {
                            let cx = editor.rect.x + editor.rect.w / 2;
                            let cy = editor.rect.y + editor.rect.h / 2;
                            let _ = input_drive::click_at(hwnd, cx, cy, false, false, cancel);
                            thread::sleep(Duration::from_millis(120));
                        }
                    }
                }
            }

            let expected = format!("0VR1D3 M5 Drive run #{i}/5 - verified SendInput");
            let res = input_drive::replace_text_via_drive(hwnd, &expected, cancel).and_then(|()| {
                thread::sleep(Duration::from_millis(EDIT_CLEAR_SETTLE_MS));
                let r = input_drive::press_key_chord(hwnd, "ctrl+s", cancel);
                thread::sleep(Duration::from_millis(EDIT_CLEAR_SETTLE_MS));
                r
            });

            let (matched, actual) = if res.is_ok() {
                poll_file_until_matches(&file_path, &expected)
            } else {
                let raw = fs::read_to_string(&file_path).unwrap_or_default();
                (false, raw.trim_end_matches(['\r', '\n']).to_string())
            };

            if res.is_ok() && matched {
                println!("Run {i}/5: PASS (len={})", actual.len());
                passed += 1;
            } else {
                println!(
                    "Run {i}/5: FAIL (res={res:?}, expected_len={}, disk_len={}, expected={expected:?}, actual={actual:?})",
                    expected.chars().count(),
                    actual.chars().count()
                );
            }
        }

        println!("\n--- Stress Test: Mid-Typing Esc x2 Stop ---");
        println!("Click into Notepad's blank area, then press Enter here.");
        println!("Once typing begins, press PHYSICAL Esc TWICE within 500 ms!");
        wait_enter("Press Enter to start 400-character chunked typing... ");
        thread::sleep(Duration::from_millis(250));

        let _ = backend.focus_window(notepad.index);
        thread::sleep(Duration::from_millis(300));
        // Wait for physical Enter and modifiers to release BEFORE arming drive_active so
        // trailing Enter key-up cannot spuriously pause the stress test.
        wait_until_start_keys_released();
        global_safety().start_new_task(true);
        let cancel = global_safety().cancel_flag();
        let long_text = "STOP_TEST_0VR1D3_".repeat(25);
        let outcome = input_drive::type_text_chunked(hwnd, &long_text, cancel);
        let cancelled = global_safety().is_cancelled();
        let paused = global_safety().is_paused();
        thread::sleep(Duration::from_millis(150));
        let stuck = stuck_modifiers();

        println!("Typing stopped with: {outcome:?}");
        println!("Cancelled: {cancelled} | Paused: {paused}");
        println!("Stuck modifiers: {stuck:?}");

        let _ = backend.perform(
            &Action::Finish {
                success: passed == 5 && stuck.is_empty(),
                summary: "m5 done".into(),
            },
            &Default::default(),
            Mode::Drive,
            cancel,
        );

        if passed == 5 && stuck.is_empty() && (cancelled || paused) {
            println!("\nM5 DRIVE TEST: PASS (5/5 saves, clean stop, zero stuck keys)");
        } else {
            println!(
                "\nM5 DRIVE TEST: INCOMPLETE ({passed}/5 saves, cancelled={cancelled}, paused={paused}, stuck={stuck:?})"
            );
            std::process::exit(1);
        }
    }
}

fn main() {
    #[cfg(windows)]
    win::run();
    #[cfg(not(windows))]
    println!("m5_drive_test is a Windows-only test utility.");
}

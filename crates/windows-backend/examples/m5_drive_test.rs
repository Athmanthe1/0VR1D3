//! Standalone Spec M5 verification binary for Windows (`Drive` mode `SendInput`).
//!
//! 1. Opens/focuses Notepad, writes a unique line, and saves to a temp file 5 times.
//! 2. Runs a mid-typing pause/stop stress test: types a long chunked string and prompts
//!    you to press `Esc ×2` mid-typing, verifying cancellation and zero stuck modifier keys.

#[cfg(windows)]
mod win {
    use exec_core::engine::Backend;
    use exec_core::types::{Action, Mode, Outcome};
    use std::fs;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
        VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    };
    use windows_backend::{
        enable_per_monitor_dpi_aware, global_safety, input_drive, start_input_hooks, WindowsBackend,
    };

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
        println!("Please open that file in Notepad first (so Ctrl+S saves directly without Save As dialog),");
        println!("or run `notepad.exe \"{}\"`.", file_path.display());
        wait_enter("Press Enter when Notepad is open with that file visible... ");

        let mut backend = WindowsBackend::new();
        let windows = backend.list_windows().unwrap_or_default();
        let Some(notepad) = windows
            .iter()
            .find(|w| w.app == "notepad.exe" || w.title.to_ascii_lowercase().contains("notepad"))
        else {
            eprintln!("ERROR: Notepad window not found.");
            std::process::exit(1);
        };
        let hwnd = notepad.hwnd;
        let _ = backend.focus_window(notepad.index);
        thread::sleep(Duration::from_millis(400));

        let mut passed = 0u32;
        for i in 1..=5 {
            global_safety().start_new_task(true);
            let cancel = global_safety().cancel_flag();
            let snap = match backend.observe() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Iter {i}: observe failed: {e}");
                    continue;
                }
            };
            let _ = backend.focus_window(notepad.index);
            thread::sleep(Duration::from_millis(150));

            let expected = format!("0VR1D3 M5 Drive run #{i}/5 — verified SendInput");
            // Select all & type directly using M5 Drive helpers so Notepad handles it uniformly.
            let res = input_drive::press_key_chord(hwnd, "ctrl+a", cancel)
                .and_then(|()| input_drive::type_text_chunked(hwnd, &expected, cancel))
                .and_then(|()| input_drive::press_key_chord(hwnd, "ctrl+s", cancel));

            thread::sleep(Duration::from_millis(350));
            let disk = fs::read_to_string(&file_path).unwrap_or_default();
            let ok = res.is_ok() && disk.contains(&expected);
            println!(
                "Run {i}/5: {} (res={res:?}, disk_len={})",
                if ok { "PASS" } else { "FAIL" },
                disk.len()
            );
            if ok {
                passed += 1;
            }
            let _ = snap;
        }

        println!("\n--- Stress Test: Mid-Typing Esc x2 Stop ---");
        println!("Click into Notepad's blank area, then press Enter here.");
        println!("Once typing begins, press PHYSICAL Esc TWICE within 500 ms!");
        wait_enter("Press Enter to start 400-character chunked typing... ");

        let _ = backend.focus_window(notepad.index);
        thread::sleep(Duration::from_millis(300));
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
        let _ = Outcome::NoChange;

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

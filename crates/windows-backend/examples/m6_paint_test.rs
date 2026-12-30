//! Standalone Spec M6 verification binary for Windows (WGC `screenshot` + `click_point`).
//!
//! 1. Finds (or opens) Microsoft Paint (`mspaint.exe`).
//! 2. Captures a single-window WGC screenshot via `backend.perform(&Action::Screenshot, ...)`
//!    (so `last_capture` is stored through the exact production path), saves the returned PNG
//!    bytes to `ovr1d3_m6_paint.png` for inspection (`<= 1280 px` wide, 0VR1D3 hidden).
//! 3. Prints exact `CaptureMeta`, waits for user to pick Brush/Pencil, re-focuses Paint
//!    (preserving `last_capture`), and executes `click_point(x, y)` in `Mode::Drive`.

#[cfg(windows)]
mod win {
    use exec_core::engine::Backend;
    use exec_core::types::{Action, Mode, Outcome, Snapshot};
    use std::fs;
    use std::io::{self, Write};
    use std::thread;
    use std::time::Duration;
    use windows_backend::{
        enable_per_monitor_dpi_aware, global_safety, start_input_hooks, WindowsBackend,
        MAX_SCREENSHOT_WIDTH,
    };

    fn wait_enter(prompt: &str) {
        print!("{prompt}");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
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

        let args: Vec<String> = std::env::args().collect();
        let cli_xy: Option<(i32, i32)> = if args.len() >= 3 {
            match (args[1].parse::<i32>(), args[2].parse::<i32>()) {
                (Ok(x), Ok(y)) => Some((x, y)),
                _ => None,
            }
        } else {
            None
        };

        println!("=== 0VR1D3 M6 WGC Screenshot & click_point Verification ===");
        let mut backend = WindowsBackend::new();
        global_safety().start_new_task(true);
        let cancel = global_safety().cancel_flag();

        let windows = backend.list_windows().unwrap_or_default();
        let paint = windows
            .iter()
            .find(|w| w.app == "mspaint.exe" || w.title.to_ascii_lowercase().contains("paint"))
            .cloned();

        let target_hwnd = if let Some(w) = paint {
            let _ = backend.focus_window(w.index);
            thread::sleep(Duration::from_millis(400));
            w.hwnd
        } else {
            println!("Paint not open; launching via safe Start Menu open_app...");
            let res = backend.perform(
                &Action::OpenApp {
                    name: "Paint".into(),
                },
                &Snapshot::default(),
                Mode::Drive,
                cancel,
            );
            println!("OpenApp outcome: {res:?}");
            thread::sleep(Duration::from_millis(1200));
            match backend.target_hwnd() {
                Some(h) => h,
                None => {
                    eprintln!("ERROR: could not find Paint window after launch.");
                    std::process::exit(1);
                }
            }
        };

        backend.set_target_hwnd(target_hwnd);
        println!("Capturing Paint via Windows Graphics Capture...");
        let shot_outcome = backend.perform(
            &Action::Screenshot,
            &Snapshot::default(),
            Mode::Drive,
            cancel,
        );
        let png_bytes = match shot_outcome {
            Outcome::Image(bytes) => bytes,
            other => {
                eprintln!("FAIL: screenshot failed: {other:?}");
                std::process::exit(1);
            }
        };

        let out_path = "ovr1d3_m6_paint.png";
        if let Err(e) = fs::write(out_path, &png_bytes) {
            eprintln!("FAIL: could not write {out_path}: {e}");
            std::process::exit(1);
        }

        let Some(meta) = backend.last_capture_meta() else {
            eprintln!("FAIL: CaptureMeta missing after screenshot");
            std::process::exit(1);
        };
        println!("Saved {out_path} ({} bytes)", png_bytes.len());
        println!(
            "CaptureMeta: window_rect={:?}, orig={}x{}, scaled={}x{}",
            meta.window_rect,
            meta.orig_width,
            meta.orig_height,
            meta.scaled_width,
            meta.scaled_height
        );

        let width_ok = meta.scaled_width <= MAX_SCREENSHOT_WIDTH;
        println!(
            "Width <= {MAX_SCREENSHOT_WIDTH}px: {}",
            if width_ok { "PASS" } else { "FAIL" }
        );

        let (tx, ty) = cli_xy.unwrap_or((
            (meta.scaled_width / 2) as i32,
            (meta.scaled_height / 2) as i32,
        ));
        println!("Target screenshot pixel: ({tx}, {ty})");
        if let Ok((sx, sy)) = meta.to_screen_point(tx, ty) {
            println!("Mapped physical screen pixel: ({sx}, {sy})");
        }

        wait_enter("Select the Brush/Pencil tool in Paint, keep Paint visible, then press Enter to click_point... ");
        thread::sleep(Duration::from_millis(200));

        // Re-focus Paint so PowerShell doesn't hold foreground focus; backend preserves
        // `last_capture` when re-focusing the same target HWND.
        match backend.list_windows() {
            Ok(ws) => {
                if let Some(pw) = ws.iter().find(|w| w.hwnd == target_hwnd) {
                    if let Err(e) = backend.focus_window(pw.index) {
                        eprintln!("WARNING: focus_window(Paint) failed: {e}");
                    }
                } else {
                    eprintln!("WARNING: Paint HWND {target_hwnd:#x} not found during refocus");
                }
            }
            Err(e) => eprintln!("WARNING: list_windows failed during refocus: {e}"),
        }
        thread::sleep(Duration::from_millis(350));

        if backend.last_capture_meta().is_none() {
            eprintln!("FAIL: last_capture metadata was lost before click_point");
            std::process::exit(1);
        }

        global_safety().start_new_task(true);
        let cancel = global_safety().cancel_flag();
        let click_outcome = backend.perform(
            &Action::ClickPoint { x: tx, y: ty },
            &Snapshot::default(),
            Mode::Drive,
            cancel,
        );
        println!("click_point outcome: {click_outcome:?}");

        if width_ok && matches!(click_outcome, Outcome::Done(_)) {
            println!("\nM6 PAINT TEST: PASS (inspect {out_path} and Paint canvas dot)");
        } else {
            println!("\nM6 PAINT TEST: FAIL");
            std::process::exit(1);
        }
    }
}

fn main() {
    #[cfg(windows)]
    win::run();
    #[cfg(not(windows))]
    println!("m6_paint_test is a Windows-only test utility.");
}

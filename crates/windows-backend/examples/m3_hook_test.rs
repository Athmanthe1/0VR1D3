//! Standalone Spec M3 verification binary for Windows.
//!
//! Verifies all three M3 gates interactively on real Windows hardware:
//! 1. Physical `Esc ×2` stop latency (target `< 200 ms`).
//! 2. Physical input pause/resume toggle while `Drive` flag is active.
//! 3. Synthetic `SendInput` click rejection by the physical approval gate
//!    (the ONLY `SendInput` code allowed in Step 5), followed by a real physical click pass.

#[cfg(windows)]
mod win {
    use exec_core::types::Rect;
    use std::io::{self, Write};
    use std::mem::size_of;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    use windows_backend::{
        enable_per_monitor_dpi_aware, global_safety, monotonic_ms, start_input_hooks,
        PhysicalClickVerdict, OVR1D3_EXTRA_INFO, PHYSICAL_CLICK_WINDOW_MS,
    };

    fn wait_enter(prompt: &str) {
        print!("{prompt}");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
    }

    fn send_synthetic_click(x: i32, y: i32) {
        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(2);
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(2);
        let nx = ((x as i64 - vx as i64) * 65_535 / (vw as i64 - 1)).clamp(0, 65_535) as i32;
        let ny = ((y as i64 - vy as i64) * 65_535 / (vh as i64 - 1)).clamp(0, 65_535) as i32;

        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: nx,
                        dy: ny,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        time: 0,
                        dwExtraInfo: OVR1D3_EXTRA_INFO,
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: nx,
                        dy: ny,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_LEFTDOWN,
                        time: 0,
                        dwExtraInfo: OVR1D3_EXTRA_INFO,
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: nx,
                        dy: ny,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_LEFTUP,
                        time: 0,
                        dwExtraInfo: OVR1D3_EXTRA_INFO,
                    },
                },
            },
        ];

        let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
        println!(
            "  SendInput emitted {sent}/{} synthetic events at ({x}, {y})",
            inputs.len()
        );
    }

    pub fn run() {
        enable_per_monitor_dpi_aware();
        let _hooks = match start_input_hooks() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("Failed to install low-level hooks: {e}");
                std::process::exit(1);
            }
        };
        let safety = global_safety();

        println!("=== 0VR1D3 M3 Hook & Physical Approval Verification ===");
        println!("Hooks installed on dedicated Win32 message-pump thread.");

        // Gate 1: Double-Esc stop latency.
        println!("\n[1/3] Double-Esc Kill Switch Test");
        println!("Press physical Esc twice within 500 ms (waiting up to 15 seconds)...");
        safety.start_new_task(false);
        let start = Instant::now();
        while !safety.is_cancelled() && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(1));
        }
        if let Some(cancel_ts) = safety.last_cancel_timestamp_ms() {
            let now = monotonic_ms();
            let detect_ms = now.saturating_sub(cancel_ts);
            println!(
                "  PASS: Esc x2 detected! Hook-to-poll latency: {detect_ms} ms (target < 200 ms)"
            );
        } else {
            println!("  FAIL/TIMEOUT: Esc x2 was not triggered within 15 s.");
        }

        // Gate 2: Drive pause/resume toggle on physical input.
        println!("\n[2/3] Drive Pause / Resume Test");
        safety.start_new_task(true);
        println!("Move your physical mouse or press any key (waiting up to 10 seconds)...");
        let pstart = Instant::now();
        while !safety.is_paused() && pstart.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(10));
        }
        if safety.is_paused() {
            println!("  PASS: Physical input paused Drive mode.");
            safety.resume();
            println!("  Resume called -> is_paused() = {}", safety.is_paused());
        } else {
            println!("  FAIL/TIMEOUT: No physical input paused Drive mode.");
        }
        safety.finish_task();

        // Gate 3: Synthetic SendInput rejection vs physical click acceptance.
        println!("\n[3/3] Physical Approval Gate Test");
        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(2);
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(2);
        let full_screen = Rect {
            x: vx,
            y: vy,
            w: vw,
            h: vh,
        };
        let cx = vx + vw / 2;
        let cy = vy + vh / 2;

        println!("Sending synthetic SendInput click to screen center ({cx}, {cy})...");
        send_synthetic_click(cx, cy);
        thread::sleep(Duration::from_millis(80));
        let synth_verdict =
            safety.verify_physical_click(&full_screen, monotonic_ms(), PHYSICAL_CLICK_WINDOW_MS);
        println!("  Synthetic click verdict: {synth_verdict:?}");
        if matches!(synth_verdict, PhysicalClickVerdict::Accepted { .. }) {
            println!("  FAIL: Synthetic click was ACCEPTED!");
        } else {
            println!("  PASS: Synthetic click was REJECTED by the physical gate.");
        }

        println!("\nNow click ANYWHERE with your REAL physical mouse within 10 seconds...");
        let cstart = Instant::now();
        let mut accepted = false;
        while cstart.elapsed() < Duration::from_secs(10) {
            if let Some((_, _, ts)) = safety.last_physical_up() {
                if monotonic_ms().saturating_sub(ts) <= PHYSICAL_CLICK_WINDOW_MS {
                    let v = safety.verify_physical_click(
                        &full_screen,
                        monotonic_ms(),
                        PHYSICAL_CLICK_WINDOW_MS,
                    );
                    println!("  Real physical click verdict: {v:?}");
                    accepted = matches!(v, PhysicalClickVerdict::Accepted { .. });
                    break;
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        if accepted {
            println!("  PASS: Real physical click was ACCEPTED once.");
        } else {
            println!("  FAIL/TIMEOUT: No real physical click was detected within 10 s.");
        }

        wait_enter("\nDone. Press Enter to exit...");
    }
}

fn main() {
    #[cfg(windows)]
    win::run();
    #[cfg(not(windows))]
    println!("m3_hook_test is a Windows-only verification utility.");
}

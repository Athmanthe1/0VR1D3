//! Spec M1 test tool: waits 2 seconds so you can focus Notepad, Calculator,
//! Explorer, Settings, or Chrome, then runs `observe()` and prints the window
//! metadata and numbered UI controls with physical virtual-desktop pixel bounds.

use exec_core::engine::Backend;
use exec_core::policy::Config as PolicyConfig;
use std::thread;
use std::time::{Duration, Instant};
use windows_backend::{enable_per_monitor_dpi_aware, format_window_list, WindowsBackend};

fn main() {
    enable_per_monitor_dpi_aware();
    let mut backend = WindowsBackend::new();

    println!("0VR1D3 M1 UIA Dump");
    println!("Focus the target window (Notepad, Calculator, Explorer, Settings, or Chrome)...");
    thread::sleep(Duration::from_secs(2));

    let started = Instant::now();
    match backend.observe() {
        Ok(snap) => {
            let elapsed = started.elapsed();
            println!();
            println!("app:        {}", snap.app);
            println!("title:      {}", snap.title);
            println!("elevated:   {}", snap.elevated);
            println!("own_window: {}", snap.own_window);
            println!(
                "elements:   {} (in {} ms)",
                snap.elements.len(),
                elapsed.as_millis()
            );
            println!();

            for el in &snap.elements {
                let flags = match (el.is_password, el.enabled) {
                    (true, _) => " [PASSWORD]",
                    (false, false) => " [disabled]",
                    (false, true) => "",
                };
                let val_str = match &el.value {
                    Some(v) => format!(" = {v:?}"),
                    None => String::new(),
                };
                println!(
                    "[{:>3}] {:<12} {:?}{}{}  rect=({}, {}, {}x{})  key={}",
                    el.id,
                    el.role,
                    el.name,
                    val_str,
                    flags,
                    el.rect.x,
                    el.rect.y,
                    el.rect.w,
                    el.rect.h,
                    el.key
                );
            }
        }
        Err(err) => {
            eprintln!("observe() failed: {err}");
            std::process::exit(1);
        }
    }

    println!();
    println!("Visible top-level windows (blocked titles hidden):");
    match backend.list_windows() {
        Ok(wins) => {
            for line in format_window_list(&wins, &PolicyConfig::default()) {
                println!("  {line}");
            }
        }
        Err(err) => eprintln!("list_windows() failed: {err}"),
    }
}

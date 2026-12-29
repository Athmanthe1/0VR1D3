//! Spec M2 test tool: runs `exec_core::engine::run` in `DryRun` and `Guide` mode
//! using a typed-in test planner so you can verify native Win32 `GuideOverlay`
//! accuracy at 100% / 150% DPI scaling and across dual monitors (including negative X/Y).

use exec_core::engine::{self, Backend, Human, Planner, TaskResult, Turn};
use exec_core::policy::Config as PolicyConfig;
use exec_core::types::{Action, Mode};
use std::io::{self, Write};
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::Duration;
use windows_backend::{enable_per_monitor_dpi_aware, WindowsBackend};

struct TypedPointPlanner {
    element: u32,
    label: String,
    pointed: bool,
}

impl Planner for TypedPointPlanner {
    fn outline(&mut self, goal: &str, _screen: &exec_core::types::Snapshot) -> Vec<String> {
        vec![
            format!("Highlight element {} for {goal:?}", self.element),
            "Wait for user action or screen change".into(),
        ]
    }

    fn next_action(&mut self, _turn: &Turn) -> Result<Action, String> {
        if self.pointed {
            Ok(Action::Finish {
                success: true,
                summary: format!("Guide overlay test complete for element {}", self.element),
            })
        } else {
            self.pointed = true;
            Ok(Action::PointAt {
                element: self.element,
                label: self.label.clone(),
            })
        }
    }
}

struct ConsoleHuman;

impl Human for ConsoleHuman {
    fn approve(&mut self, what: &str, why: &str) -> bool {
        println!("[approve blocked in read-only test] {what} ({why})");
        false
    }

    fn ask(&mut self, question: &str) -> Option<String> {
        println!("[ask] {question}");
        None
    }

    fn notify(&mut self, line: &str) {
        println!("  -> {line}");
    }
}

fn read_line_trimmed(prompt: &str) -> String {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut buf = String::new();
    let _ = io::stdin().read_line(&mut buf);
    buf.trim().to_string()
}

fn main() {
    enable_per_monitor_dpi_aware();
    let mut backend = WindowsBackend::new();

    println!("0VR1D3 M2 GuideOverlay Test");
    println!("Focus the target window (try 100% DPI, 150% DPI, and a second monitor)...");
    thread::sleep(Duration::from_secs(2));

    let snap = match backend.observe() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("observe() failed: {err}");
            std::process::exit(1);
        }
    };

    println!();
    println!("Target: {} — {:?}", snap.app, snap.title);
    for el in &snap.elements {
        println!(
            "[{:>3}] {:<12} {:?}  rect=({}, {}, {}x{})",
            el.id, el.role, el.name, el.rect.x, el.rect.y, el.rect.w, el.rect.h
        );
    }

    if snap.elements.is_empty() {
        eprintln!("No elements returned (window may be blocked, elevated, or empty).");
        std::process::exit(1);
    }

    println!();
    let num_str = read_line_trimmed("Enter element number to highlight: ");
    let Ok(element) = num_str.parse::<u32>() else {
        eprintln!("Invalid element number: {num_str:?}");
        std::process::exit(1);
    };
    let Some(el) = snap.element(element) else {
        eprintln!("Element {element} not found in snapshot.");
        std::process::exit(1);
    };

    let default_label = if el.name.is_empty() {
        format!("Click {}", el.role)
    } else {
        format!("Click {}", el.name)
    };
    let input_label = read_line_trimmed(&format!("Overlay label [{default_label}]: "));
    let label = if input_label.is_empty() {
        default_label
    } else {
        input_label
    };

    let cfg = PolicyConfig::default();
    let cancel = AtomicBool::new(false);
    let mut human = ConsoleHuman;

    println!();
    println!("=== 1) DryRun ===");
    let mut dry_planner = TypedPointPlanner {
        element,
        label: label.clone(),
        pointed: false,
    };
    let dry_res = engine::run(
        "Test GuideOverlay alignment",
        Mode::DryRun,
        &mut backend,
        &mut dry_planner,
        &mut human,
        &cfg,
        &cancel,
    );
    println!("DryRun result: {dry_res:?}");

    println!();
    println!("=== 2) Guide (box will stay until the target screen changes, up to 60s) ===");
    println!(
        "Target physical rect: x={}, y={}, w={}, h={}",
        el.rect.x, el.rect.y, el.rect.w, el.rect.h
    );
    let mut guide_planner = TypedPointPlanner {
        element,
        label,
        pointed: false,
    };
    let guide_res: TaskResult = engine::run(
        "Test GuideOverlay alignment",
        Mode::Guide,
        &mut backend,
        &mut guide_planner,
        &mut human,
        &cfg,
        &cancel,
    );
    println!("Guide result: {guide_res:?}");
}

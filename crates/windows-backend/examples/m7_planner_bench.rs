//! Standalone Spec M7 10-task real end-to-end planner benchmark for Windows.
//!
//! Runs against real `exec_core::engine::run`, `WindowsBackend`, and
//! `planner::MultiProviderPlanner` (Gemini primary + Groq backup failover).
//!
//! API keys are read from `GEMINI_API_KEY` / `GROQ_API_KEY` environment variables,
//! falling back to Windows Credential Manager (`SecretStore`). Zero hard-coded keys
//! or model IDs — live models are discovered via `/models`.
//!
//! Usage:
//!   m7_planner_bench.exe                 # run all 10 tasks
//!   m7_planner_bench.exe --task 1        # run only task #1
//!   m7_planner_bench.exe --provider groq # prefer Groq as primary

#[cfg(windows)]
mod bench {
    use exec_core::engine::{self, Human, StepMetrics, TaskResult};
    use exec_core::policy::Config as PolicyConfig;
    use exec_core::types::Mode;
    use planner::{
        ApiKey, Connector, ConnectorError, MultiProviderPlanner, Provider, ProviderTarget,
    };
    use std::env;
    use std::io::{self, BufRead, Write};
    use std::time::{Duration, Instant};
    use windows_backend::{
        default_store, enable_per_monitor_dpi_aware, flush_stdin_buffer, global_safety,
        list_desktop_windows, start_input_hooks, wait_until_start_keys_released, WindowsBackend,
    };

    struct BenchTask {
        id: usize,
        name: &'static str,
        mode: Mode,
        goal: &'static str,
        hint: &'static str,
        pre_target: Option<&'static str>,
    }

    const TASKS: &[BenchTask] = &[
        BenchTask {
            id: 1,
            name: "Calculator 12 + 34 =",
            mode: Mode::Drive,
            goal: "Open Calculator using open_app, compute 12 + 34 =, and finish once the display shows 46.",
            hint: "Hands off mouse/keyboard. Double-Esc stops.",
            pre_target: None,
        },
        BenchTask {
            id: 2,
            name: "Notepad short note",
            mode: Mode::Drive,
            goal: "Open Notepad using open_app and type \"Hello from 0VR1D3 M7\" into the editor, then finish without saving or deleting.",
            hint: "Hands off mouse/keyboard. Do not save.",
            pre_target: None,
        },
        BenchTask {
            id: 3,
            name: "Notepad File menu (Guide)",
            mode: Mode::Guide,
            goal: "Point at the File menu item in Notepad using point_at with label \"Click File\", then finish once the screen changes.",
            hint: "When highlighted in orange, click File physically to advance.",
            pre_target: Some("notepad"),
        },
        BenchTask {
            id: 4,
            name: "DryRun active window",
            mode: Mode::DryRun,
            goal: "Inspect the active window and propose a safe first action to interact with it.",
            hint: "DryRun executes nothing.",
            pre_target: None,
        },
        BenchTask {
            id: 5,
            name: "Background safety_test_app",
            mode: Mode::Background,
            goal: "Fill the non-password text box with \"M7 background check\" in Background mode without clicking Send or Delete, then finish.",
            hint: "Ensure safety_test_app.exe is running.",
            pre_target: Some("safety_test_app"),
        },
        BenchTask {
            id: 6,
            name: "Settings -> System/Display",
            mode: Mode::Drive,
            goal: "Open Settings using open_app, navigate to Display or System, and finish when it is visible.",
            hint: "Hands off mouse/keyboard.",
            pre_target: None,
        },
        BenchTask {
            id: 7,
            name: "File Explorer controls",
            mode: Mode::Drive,
            goal: "Open File Explorer using open_app, inspect visible navigation controls (or call list_windows), and finish without deleting or launching any file.",
            hint: "Read-only navigation only.",
            pre_target: None,
        },
        BenchTask {
            id: 8,
            name: "open_url example.com",
            mode: Mode::Drive,
            goal: "Open https://example.com using open_url and finish once the browser window shows Example Domain (or after verifying the browser switched).",
            hint: "Safe public test URL.",
            pre_target: None,
        },
        BenchTask {
            id: 9,
            name: "Paint screenshot + click_point",
            mode: Mode::Drive,
            goal: "Open Paint using open_app (or focus it), take a screenshot using screenshot, then use click_point to click near the center of the white canvas once, and finish.",
            hint: "click_point requires your explicit physical approval.",
            pre_target: Some("mspaint"),
        },
        BenchTask {
            id: 10,
            name: "Switch between two windows",
            mode: Mode::Drive,
            goal: "Call list_windows to inspect open non-blocked windows, call focus_window to switch to another open non-blocked window, and finish.",
            hint: "Keep at least two normal apps open (e.g. Notepad + Calculator).",
            pre_target: None,
        },
    ];

    struct BenchHuman {
        steps: usize,
        observe_ms_sum: u64,
        llm_ms_sum: u64,
        last_attempt: Option<String>,
    }

    impl BenchHuman {
        fn new() -> Self {
            Self {
                steps: 0,
                observe_ms_sum: 0,
                llm_ms_sum: 0,
                last_attempt: None,
            }
        }
    }

    impl Human for BenchHuman {
        fn approve(&mut self, what: &str, why: &str) -> bool {
            flush_stdin_buffer();
            println!("  [APPROVAL REQUIRED] {what}");
            println!("  Reason: {why}");
            print!("  Approve physically? Type 'y' + Enter (anything else declines): ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            if io::stdin().lock().read_line(&mut line).is_err() {
                return false;
            }
            line.trim().eq_ignore_ascii_case("y")
        }

        fn ask(&mut self, question: &str) -> Option<String> {
            flush_stdin_buffer();
            println!("  [QUESTION] {question}");
            print!("  Reply (blank cancels): ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line).ok()?;
            let trimmed = line.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }

        fn notify(&mut self, line: &str) {
            println!("    -> {line}");
        }

        fn wait_while_paused(&mut self) {
            if !global_safety().is_paused() {
                return;
            }
            let reason = global_safety().pause_reason_string();
            flush_stdin_buffer();
            println!(
                "  [PAUSED] Physical input detected ({reason}). Press Enter to resume (or Esc x2 to stop)..."
            );
            let mut buf = String::new();
            let _ = io::stdin().lock().read_line(&mut buf);
            if !global_safety().is_cancelled() {
                global_safety().resume();
            }
        }

        fn on_step_metrics(&mut self, m: StepMetrics) {
            self.steps = m.step;
            self.observe_ms_sum += m.observe_ms;
            self.llm_ms_sum += m.llm_ms;
            if let Some(ref summary) = m.attempt_summary {
                self.last_attempt = Some(summary.clone());
            }
            let detail = m.attempt_summary.as_deref().unwrap_or("ok");
            println!(
                "    [step {}] obs={}ms llm={}ms ({detail})",
                m.step, m.observe_ms, m.llm_ms
            );
        }
    }

    struct BenchResult {
        id: usize,
        name: &'static str,
        mode: Mode,
        passed: bool,
        detail: String,
        steps: usize,
        observe_ms: u64,
        llm_ms: u64,
        total_ms: u64,
        provider_model: String,
    }

    fn load_key(provider: Provider) -> Option<ApiKey> {
        let env_name = match provider {
            Provider::Gemini => "GEMINI_API_KEY",
            Provider::Groq => "GROQ_API_KEY",
            Provider::NvidiaNim => "NVIDIA_API_KEY",
        };
        if let Ok(val) = env::var(env_name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                println!(
                    "  Key for {}: loaded from {env_name}",
                    provider.display_name()
                );
                return Some(ApiKey::new(trimmed));
            }
        }
        let store = default_store();
        match store.get(provider.as_str()) {
            Ok(Some(secret)) => {
                println!(
                    "  Key for {}: loaded from {}",
                    provider.display_name(),
                    store.backend_label()
                );
                Some(ApiKey::new(secret.as_str()))
            }
            _ => None,
        }
    }

    fn discover_target(
        connector: &Connector,
        rt: &tokio::runtime::Runtime,
        provider: Provider,
        api_key: ApiKey,
    ) -> Option<ProviderTarget> {
        let models = match rt.block_on(connector.list_models(provider, &api_key)) {
            Ok(m) if !m.is_empty() => m,
            Ok(_) => {
                eprintln!("  {}: no usable models returned", provider.display_name());
                return None;
            }
            Err(e) => {
                eprintln!("  {}: list_models failed: {e}", provider.display_name());
                return None;
            }
        };

        let vision_model = models
            .iter()
            .find(|m| m.supports_vision)
            .map(|m| m.id.clone());

        println!(
            "  {}: {} live models discovered (vision: {})",
            provider.display_name(),
            models.len(),
            vision_model.as_deref().unwrap_or("none")
        );

        let mut selected_planner: Option<planner::ModelInfo> = None;
        for candidate in models.iter().take(15) {
            if connector
                .circuit_breaker()
                .is_permanently_disabled(provider, &candidate.id)
            {
                eprintln!("  skipping {}: already marked unavailable", candidate.id);
                continue;
            }
            let probe = rt.block_on(connector.chat_once(
                provider,
                &candidate.id,
                &api_key,
                "Reply with OK",
            ));
            match probe {
                Ok(_) => {
                    println!(
                        "  {} probe ok: {} (vision={})",
                        provider.display_name(),
                        candidate.id,
                        candidate.supports_vision
                    );
                    if selected_planner.is_none() {
                        selected_planner = Some(candidate.clone());
                    }
                    // For Gemini, keep probing up to 15 models so multiple healthy free-tier
                    // flash models are confirmed active? Return on first healthy model for
                    // Groq/NIM to save probe latency; for Gemini stop once we have 1 healthy
                    // primary and keep all remaining non-disabled models in fallback_models.
                    break;
                }
                Err(ConnectorError::ModelUnavailable { message, .. }) => {
                    connector
                        .circuit_breaker()
                        .disable_permanently(provider, &candidate.id);
                    eprintln!("  skipping {}: unavailable ({message})", candidate.id);
                }
                Err(ref err @ ConnectorError::RateLimited { ref message, .. }) => {
                    if planner::connector::is_daily_quota_error(err) {
                        connector.circuit_breaker().trip_long(
                            provider,
                            &candidate.id,
                            planner::connector::DAILY_QUOTA_COOLDOWN,
                        );
                        eprintln!("  skipping {}: daily quota ({message})", candidate.id);
                    } else {
                        eprintln!("  skipping {}: rate limited ({message})", candidate.id);
                    }
                }
                Err(ConnectorError::Network(msg)) => {
                    eprintln!("  skipping {}: network ({msg})", candidate.id);
                }
                Err(e) => {
                    eprintln!("  skipping {}: {e}", candidate.id);
                }
            }
        }
        let chosen = selected_planner?;
        println!(
            "  {} selected planner={} vision={}",
            provider.display_name(),
            chosen.id,
            vision_model.as_deref().unwrap_or(&chosen.id)
        );
        let healthy_fallbacks: Vec<planner::ModelInfo> = models
            .into_iter()
            .filter(|m| {
                !connector
                    .circuit_breaker()
                    .is_permanently_disabled(provider, &m.id)
            })
            .collect();
        Some(
            ProviderTarget::new(provider, chosen.id, api_key)
                .with_supports_vision(chosen.supports_vision)
                .with_vision_model(vision_model)
                .with_fallback_models(healthy_fallbacks),
        )
    }

    fn parse_args() -> (Option<usize>, Option<Provider>) {
        let mut only_task = None;
        let mut preferred_provider = None;
        let args: Vec<String> = env::args().collect();
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--task" if i + 1 < args.len() => {
                    if let Ok(n) = args[i + 1].parse::<usize>() {
                        if (1..=TASKS.len()).contains(&n) {
                            only_task = Some(n);
                        }
                    }
                    i += 1;
                }
                "--provider" if i + 1 < args.len() => {
                    preferred_provider = match args[i + 1].to_ascii_lowercase().as_str() {
                        "gemini" => Some(Provider::Gemini),
                        "groq" => Some(Provider::Groq),
                        "nvidia_nim" | "nvidia" | "nim" => Some(Provider::NvidiaNim),
                        _ => None,
                    };
                    i += 1;
                }
                _ => {}
            }
            i += 1;
        }
        (only_task, preferred_provider)
    }

    fn find_pre_target_hwnd(needle: &str) -> Option<isize> {
        let q = needle.to_ascii_lowercase();
        let windows = list_desktop_windows().ok()?;
        windows
            .into_iter()
            .find(|w| {
                !w.own_window
                    && (w.app.to_ascii_lowercase().contains(&q)
                        || w.title.to_ascii_lowercase().contains(&q))
            })
            .map(|w| w.hwnd)
    }

    fn ensure_dry_run_target_hwnd(cfg: &PolicyConfig) -> Option<isize> {
        // Dismiss any lingering popup/menu (e.g., "Pop-upHost" from Task 3 Guide click)
        // before targeting the normal Notepad editor window.
        if let Some(notepad_hwnd) = find_pre_target_hwnd("notepad") {
            let _ = windows_backend::focus_window_hwnd(notepad_hwnd);
            let fg_class = windows_backend::uia_worker::window_class_for_hwnd(
                windows_backend::capture_foreground_external_hwnd().unwrap_or(0),
            );
            let active_hwnd = windows_backend::uia_worker::resolve_active_dialog_hwnd(notepad_hwnd);
            let active_class = windows_backend::uia_worker::window_class_for_hwnd(active_hwnd);
            if fg_class.contains("Popup")
                || fg_class.contains("Pop-up")
                || active_class.contains("Popup")
                || active_class.contains("Pop-up")
                || active_hwnd != notepad_hwnd
            {
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let _ =
                    windows_backend::input_drive::press_key_chord(notepad_hwnd, "escape", &cancel);
                std::thread::sleep(Duration::from_millis(150));
            }
            let _ = windows_backend::focus_window_hwnd(notepad_hwnd);
            return Some(notepad_hwnd);
        }
        if let Ok(windows) = list_desktop_windows() {
            if let Some(win) = windows.into_iter().find(|w| {
                !w.own_window
                    && !w.elevated
                    && !w.title.contains("Pop-up")
                    && !windows_backend::model::is_window_blocked(w, cfg)
            }) {
                let _ = windows_backend::focus_window_hwnd(win.hwnd);
                return Some(win.hwnd);
            }
        }
        let _ = windows_backend::shell_apps::open_app_by_name("notepad");
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
            if let Some(hwnd) = find_pre_target_hwnd("notepad") {
                let _ = windows_backend::focus_window_hwnd(hwnd);
                return Some(hwnd);
            }
        }
        None
    }

    pub fn run() {
        enable_per_monitor_dpi_aware();
        println!("=== 0VR1D3 M7 End-to-End Planner Benchmark (10 Everyday Tasks) ===");

        let (only_task, preferred_provider) = parse_args();
        let _hooks = match start_input_hooks() {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("WARNING: low-level hooks unavailable: {e}");
                None
            }
        };

        let connector = match Connector::new() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("ERROR: connector init failed: {e}");
                std::process::exit(1);
            }
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let order = match preferred_provider {
            Some(Provider::Groq) => [Provider::Groq, Provider::Gemini, Provider::NvidiaNim],
            Some(Provider::NvidiaNim) => [Provider::NvidiaNim, Provider::Gemini, Provider::Groq],
            _ => [Provider::Gemini, Provider::Groq, Provider::NvidiaNim],
        };

        let mut targets = Vec::new();
        for p in order {
            if let Some(key) = load_key(p) {
                if let Some(t) = discover_target(&connector, &rt, p, key) {
                    targets.push(t);
                }
            }
        }
        drop(rt);

        if targets.is_empty() {
            eprintln!("ERROR: no working Gemini, Groq, or NVIDIA NIM API key/model available.");
            eprintln!("Set GEMINI_API_KEY / GROQ_API_KEY / NVIDIA_API_KEY or save them in 0VR1D3 Settings.");
            std::process::exit(1);
        }

        let primary = targets.remove(0);
        let backup = if targets.is_empty() {
            None
        } else {
            Some(targets.remove(0))
        };
        let extra_backups = targets;
        let backup_summary = {
            let mut names = Vec::new();
            if let Some(ref b) = backup {
                names.push(format!("{}/{}", b.provider.as_str(), b.model));
            }
            for e in &extra_backups {
                names.push(format!("{}/{}", e.provider.as_str(), e.model));
            }
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        };
        println!(
            "\nPrimary: {}/{} | Backups: {backup_summary}",
            primary.provider.as_str(),
            primary.model,
        );

        let selected: Vec<&BenchTask> = TASKS
            .iter()
            .filter(|t| only_task.is_none_or(|n| t.id == n))
            .collect();

        let cfg = PolicyConfig::default();
        let mut results = Vec::with_capacity(selected.len());

        for task in selected {
            println!(
                "\n--- Task {}/{}: {} ({:?}) ---",
                task.id,
                TASKS.len(),
                task.name,
                task.mode
            );
            println!("  Goal: {}", task.goal);
            println!("  Note: {}", task.hint);

            if task.mode == Mode::Drive {
                wait_until_start_keys_released();
            }
            std::thread::sleep(Duration::from_millis(600));
            global_safety().start_new_task(task.mode == Mode::Drive);

            let mut planner =
                match MultiProviderPlanner::new(connector.clone(), primary.clone(), backup.clone())
                {
                    Ok(p) => p
                        .with_extra_backups(extra_backups.clone())
                        .with_cancel_check(std::sync::Arc::new(|| global_safety().is_cancelled())),
                    Err(e) => {
                        results.push(BenchResult {
                            id: task.id,
                            name: task.name,
                            mode: task.mode,
                            passed: false,
                            detail: format!("planner init failed: {e}"),
                            steps: 0,
                            observe_ms: 0,
                            llm_ms: 0,
                            total_ms: 0,
                            provider_model: format!(
                                "{}/{}",
                                primary.provider.as_str(),
                                primary.model
                            ),
                        });
                        continue;
                    }
                };

            let mut backend = WindowsBackend::new();
            if let Some(pre) = task.pre_target {
                if let Some(hwnd) = find_pre_target_hwnd(pre) {
                    println!("  Pre-target locked: {pre} (HWND={hwnd:#x})");
                    backend.set_target_hwnd(hwnd);
                }
            } else if task.id == 4 {
                if let Some(hwnd) = ensure_dry_run_target_hwnd(&cfg) {
                    println!("  Pre-target locked for DryRun: HWND={hwnd:#x}");
                    backend.set_target_hwnd(hwnd);
                }
            }

            let mut human = BenchHuman::new();
            let start = Instant::now();
            let outcome = engine::run(
                task.goal,
                task.mode,
                &mut backend,
                &mut planner,
                &mut human,
                &cfg,
                global_safety().cancel_flag(),
            );
            let total_ms = start.elapsed().as_millis() as u64;
            backend.hide_overlay();
            global_safety().finish_task();

            let (passed, detail) = match outcome {
                TaskResult::Done(s) => (true, s),
                TaskResult::Stopped(s) => (false, format!("STOPPED: {s}")),
                TaskResult::Failed(s) => (false, format!("FAILED: {s}")),
            };
            println!(
                "  Result: {} ({total_ms}ms, {} steps) — {detail}",
                if passed { "PASS" } else { "FAIL" },
                human.steps
            );

            results.push(BenchResult {
                id: task.id,
                name: task.name,
                mode: task.mode,
                passed,
                detail,
                steps: human.steps,
                observe_ms: human.observe_ms_sum,
                llm_ms: human.llm_ms_sum,
                total_ms,
                provider_model: human
                    .last_attempt
                    .unwrap_or_else(|| format!("{}/{}", primary.provider.as_str(), primary.model)),
            });
        }

        let passed_count = results.iter().filter(|r| r.passed).count();
        println!("\n=== M7 Scoreboard ===");
        println!(
            "{:<3} {:<30} {:<10} {:<5} {:>5} {:>7} {:>7} {:>8}  Provider/Model",
            "#", "Task", "Mode", "Res", "Steps", "ObsMs", "LlmMs", "TotalMs"
        );
        for r in &results {
            println!(
                "{:<3} {:<30} {:<10} {:<5} {:>5} {:>7} {:>7} {:>8}  {}",
                r.id,
                r.name,
                format!("{:?}", r.mode),
                if r.passed { "PASS" } else { "FAIL" },
                r.steps,
                r.observe_ms,
                r.llm_ms,
                r.total_ms,
                r.provider_model
            );
            if !r.passed {
                println!("      -> {}", r.detail);
            }
        }
        println!(
            "\nFinal score: {passed_count} / {} passed (M7 gate: >= 8 / 10)",
            results.len()
        );
        if results.len() == TASKS.len() && passed_count < 8 {
            std::process::exit(1);
        }
    }
}

#[cfg(windows)]
fn main() {
    bench::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("m7_planner_bench is Windows-only (requires UI Automation, SendInput, and WGC).");
}

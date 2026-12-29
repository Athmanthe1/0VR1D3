//! Manual live smoke test for Gemini and Groq connectors.
//!
//! Reads `GEMINI_API_KEY` and/or `GROQ_API_KEY` from environment variables
//! (never hardcoded). Run with:
//! `GEMINI_API_KEY=... GROQ_API_KEY=... cargo run -p planner --example smoke`

use exec_core::engine::Turn;
use exec_core::types::{Element, Mode, Snapshot};
use planner::{ApiKey, Connector, ConnectorError, Provider, ProviderTarget};

fn is_retryable_model_error(err: &ConnectorError) -> bool {
    match err {
        ConnectorError::ModelUnavailable { .. } => true,
        ConnectorError::BadResponse(msg) => {
            msg.contains("HTTP 400")
                && (msg.contains("Interactions API") || msg.to_lowercase().contains("not support"))
        }
        _ => false,
    }
}

fn synthetic_notepad_screen() -> Snapshot {
    Snapshot {
        app: "notepad.exe".into(),
        title: "Untitled - Notepad".into(),
        elevated: false,
        own_window: false,
        elements: vec![
            Element {
                id: 1,
                key: "k1".into(),
                role: "edit".into(),
                name: "Text editor".into(),
                value: Some(String::new()),
                enabled: true,
                is_password: false,
                ..Default::default()
            },
            Element {
                id: 2,
                key: "k2".into(),
                role: "menuitem".into(),
                name: "File".into(),
                value: None,
                enabled: true,
                is_password: false,
                ..Default::default()
            },
        ],
    }
}

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("create tokio runtime");
    let conn = Connector::new().expect("create connector");
    let screen = synthetic_notepad_screen();

    let mut tested_any = false;
    let mut all_ok = true;

    for (provider, env_name) in [
        (Provider::Gemini, "GEMINI_API_KEY"),
        (Provider::Groq, "GROQ_API_KEY"),
    ] {
        let Ok(raw_key) = std::env::var(env_name) else {
            println!("[SKIP] {provider}: {env_name} not set");
            continue;
        };
        if raw_key.trim().is_empty() {
            println!("[SKIP] {provider}: {env_name} is empty");
            continue;
        }
        tested_any = true;
        let api_key = ApiKey::new(raw_key);

        // 1. Live model list (print first 10 filtered IDs)
        print!("[TEST] {provider} list_models ... ");
        let models = match rt.block_on(conn.list_models(provider, &api_key)) {
            Ok(list) if !list.is_empty() => {
                println!("PASS ({} usable models)", list.len());
                println!("       First {} models:", list.len().min(10));
                for (idx, m) in list.iter().take(10).enumerate() {
                    println!("         {}. {}", idx + 1, m.id);
                }
                list
            }
            Ok(_) => {
                println!("FAIL (0 usable models returned)");
                all_ok = false;
                continue;
            }
            Err(e) => {
                println!("FAIL -> {e}");
                all_ok = false;
                continue;
            }
        };

        // 2. Live chat_once (fall back to next listed model only on 400 unsupported API or 404 unavailable)
        let mut chosen_model: Option<String> = None;
        for m in models.iter().take(5) {
            print!("[TEST] {provider} chat_once ({}) ... ", m.id);
            match rt.block_on(conn.chat_once(provider, &m.id, &api_key, "Reply with exactly: OK")) {
                Ok(reply) => {
                    let snippet: String = reply.trim().chars().take(80).collect();
                    println!("PASS -> {snippet:?}");
                    chosen_model = Some(m.id.clone());
                    break;
                }
                Err(e) if is_retryable_model_error(&e) => {
                    println!("SKIP ({e}); trying next listed model");
                }
                Err(e) => {
                    println!("FAIL -> {e}");
                    all_ok = false;
                    break;
                }
            }
        }
        if chosen_model.is_none() {
            println!("[TEST] {provider} chat_once ... FAIL (no compatible model succeeded)");
            all_ok = false;
        }

        // 3. Real single-tool-call check on synthetic Notepad snapshot
        if let Some(model_id) = chosen_model {
            let target = ProviderTarget::new(provider, &model_id, api_key.clone());
            let outline = vec!["Type buy milk into the text editor".to_string()];
            let log: Vec<String> = Vec::new();
            let turn = Turn {
                goal: "write \"buy milk\" in Notepad",
                mode: Mode::Drive,
                outline: &outline,
                log: &log,
                screen: &screen,
                image: None,
            };
            print!("[TEST] {provider} plan_next_action ({model_id}) ... ");
            match rt.block_on(conn.plan_next_action(&target, &turn)) {
                Ok(action) => println!("PASS -> {action:?}"),
                Err(e) => {
                    println!("FAIL -> {e}");
                    all_ok = false;
                }
            }
        }

        // 4. Intentionally invalid key check
        print!("[TEST] {provider} invalid key ... ");
        let bad_key = ApiKey::new("invalid-key-smoke-test-00000");
        match rt.block_on(conn.test_key(provider, &bad_key)) {
            Err(ConnectorError::InvalidKey(msg)) => println!("PASS -> InvalidKey: {msg}"),
            Err(other) => {
                println!("WARN -> expected InvalidKey, got: {other}");
                all_ok = false;
            }
            Ok(n) => {
                println!("FAIL -> expected InvalidKey, got Ok({n})");
                all_ok = false;
            }
        }
    }

    if !tested_any {
        eprintln!("Set GEMINI_API_KEY and/or GROQ_API_KEY to run the live smoke test.");
        std::process::exit(2);
    }
    if !all_ok {
        std::process::exit(1);
    }
    println!("All live smoke checks passed.");
}

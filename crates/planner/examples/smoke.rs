//! Manual live smoke test for Gemini and Groq connectors.
//!
//! Reads `GEMINI_API_KEY` and/or `GROQ_API_KEY` from environment variables
//! (never hardcoded). Run with:
//! `GEMINI_API_KEY=... GROQ_API_KEY=... cargo run -p planner --example smoke`

use planner::{ApiKey, Connector, ConnectorError, Provider};

fn main() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("create tokio runtime");
    let conn = Connector::new().expect("create connector");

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

        // 1. Live model list
        print!("[TEST] {provider} list_models ... ");
        match rt.block_on(conn.list_models(provider, &api_key)) {
            Ok(models) if !models.is_empty() => {
                println!(
                    "PASS ({} usable models, first: {})",
                    models.len(),
                    models[0].id
                );
                let chosen = &models[0].id;

                // 2. Live chat_once using the first discovered model
                print!("[TEST] {provider} chat_once ({chosen}) ... ");
                match rt.block_on(conn.chat_once(
                    provider,
                    chosen,
                    &api_key,
                    "Reply with exactly: OK",
                )) {
                    Ok(reply) => {
                        let snippet: String = reply.trim().chars().take(80).collect();
                        println!("PASS -> {snippet:?}");
                    }
                    Err(e) => {
                        println!("FAIL -> {e}");
                        all_ok = false;
                    }
                }
            }
            Ok(_) => {
                println!("FAIL (0 usable models returned)");
                all_ok = false;
            }
            Err(e) => {
                println!("FAIL -> {e}");
                all_ok = false;
            }
        }

        // 3. Intentionally invalid key check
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

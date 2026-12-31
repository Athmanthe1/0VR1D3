//! Offline unit tests for `crates/planner` using a local loopback HTTP server.

use crate::connector::{Connector, MultiProviderPlanner};
use crate::prompt::{
    format_user_message, gemini_tools_json, max_user_message_chars, openai_tools_json,
    parse_action, TOOL_NAMES,
};
use crate::providers::{format_error_chain, format_reqwest_cause};
use crate::types::{ApiKey, ConnectorError, Provider, ProviderTarget};
use exec_core::engine::{Planner, Turn};
use exec_core::types::{Action, Direction, Element, Mode, Snapshot};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Clone)]
struct MockResponse {
    status: u16,
    reason: &'static str,
    retry_after: Option<&'static str>,
    extra_headers: Vec<(&'static str, &'static str)>,
    body: String,
}

impl MockResponse {
    fn json(status: u16, reason: &'static str, val: Value) -> Self {
        Self {
            status,
            reason,
            retry_after: None,
            extra_headers: Vec::new(),
            body: val.to_string(),
        }
    }
    fn json_with_headers(
        status: u16,
        reason: &'static str,
        val: Value,
        extra_headers: Vec<(&'static str, &'static str)>,
    ) -> Self {
        Self {
            status,
            reason,
            retry_after: None,
            extra_headers,
            body: val.to_string(),
        }
    }
    fn json_retry_after(val: Value, secs: &'static str) -> Self {
        Self {
            status: 429,
            reason: "Too Many Requests",
            retry_after: Some(secs),
            extra_headers: Vec::new(),
            body: val.to_string(),
        }
    }
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    queue: Arc<Mutex<VecDeque<MockResponse>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let expected = responses.len();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let requests = Arc::new(Mutex::new(Vec::new()));

        let q = Arc::clone(&queue);
        let reqs = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            for _ in 0..expected {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if let Some(req) = read_http_request(&mut stream) {
                    reqs.lock().unwrap().push(req);
                }
                let resp = q.lock().unwrap().pop_front().unwrap_or_else(|| {
                    MockResponse::json(
                        500,
                        "Internal Server Error",
                        json!({"error":{"message":"no queued response"}}),
                    )
                });
                write_http_response(&mut stream, &resp);
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            requests,
            queue,
            handle: Some(handle),
        }
    }

    fn take_requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if self.queue.lock().unwrap().is_empty() {
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buf = Vec::new();
    let mut temp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut temp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&temp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos;
            break;
        }
    }
    let header_bytes = &buf[..header_end];
    let header_text = String::from_utf8_lossy(header_bytes).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }
    let body_start = header_end + 4;
    let mut body_bytes = buf[body_start..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream.read(&mut temp).ok()?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&temp[..n]);
    }
    body_bytes.truncate(content_length);
    let body = String::from_utf8_lossy(&body_bytes).to_string();
    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

fn write_http_response(stream: &mut TcpStream, resp: &MockResponse) {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.reason,
        resp.body.len()
    );
    if let Some(ra) = resp.retry_after {
        head.push_str(&format!("Retry-After: {ra}\r\n"));
    }
    for (k, v) in &resp.extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(resp.body.as_bytes());
    let _ = stream.flush();
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

fn connector_for(entries: &[(Provider, String)]) -> Connector {
    let map: HashMap<Provider, String> = entries.iter().cloned().collect();
    Connector::with_base_urls(&map).expect("connector")
}

fn sample_screen() -> Snapshot {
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

#[test]
fn gemini_lists_and_filters_usable_models() {
    let srv = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "models": [
                {
                    "name": "models/antigravity-preview-05-2026",
                    "displayName": "Antigravity Preview",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.5-flash-native-audio-preview",
                    "displayName": "Gemini Native Audio",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.5-flash-image",
                    "displayName": "Gemini Image",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-live-2.5-flash",
                    "displayName": "Gemini Live",
                    "supportedGenerationMethods": ["generateContent", "bidiGenerateContent"]
                },
                {
                    "name": "models/gemini-robotics-er-1.5-preview",
                    "displayName": "Gemini Robotics",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.5-pro-preview",
                    "displayName": "Gemini 2.5 Pro Preview",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemma-3-27b-it",
                    "displayName": "Gemma 3 27B",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.5-flash",
                    "displayName": "Gemini 2.5 Flash",
                    "inputTokenLimit": 1048576,
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/text-embedding-004",
                    "displayName": "Text Embedding",
                    "supportedGenerationMethods": ["embedContent"]
                },
                {
                    "name": "models/gemini-2.5-flash-preview-tts",
                    "displayName": "Gemini TTS",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/imagen-3.0-generate-002",
                    "displayName": "Imagen",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/deep-research-pro-preview",
                    "displayName": "Deep Research",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-3.5-transcribe",
                    "displayName": "Gemini 3.5 Transcribe",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-3.5-flash-lite",
                    "displayName": "Gemini 3.5 Flash Lite",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-3.8-flash",
                    "displayName": "Gemini 3.8 Flash",
                    "inputTokenLimit": 1048576,
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-3.8-pro-preview",
                    "displayName": "Gemini 3.8 Pro Preview",
                    "supportedGenerationMethods": ["generateContent"]
                }
            ]
        }),
    )]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    let key = ApiKey::new("AIzaTestSecretKey12345");
    let models = rt()
        .block_on(conn.list_models(Provider::Gemini, &key))
        .expect("list models");

    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "gemini-3.8-flash",
            "gemini-3.8-pro-preview",
            "gemini-3.5-flash-lite",
            "gemini-2.5-flash",
            "gemini-2.5-pro-preview",
            "gemma-3-27b-it"
        ]
    );
    assert_eq!(models[0].display_name, "Gemini 3.8 Flash");
    assert!(models[0].supports_vision);
    assert_eq!(models[0].context_window, Some(1048576));

    let reqs = srv.take_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(
        reqs[0].headers.get("x-goog-api-key").map(String::as_str),
        Some("AIzaTestSecretKey12345")
    );
    assert!(!reqs[0].path.contains("AIzaTestSecretKey12345"));
}

#[test]
fn groq_lists_and_filters_usable_models() {
    let srv = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "data": [
                { "id": "allam-2-7b", "active": true, "context_window": 4096 },
                { "id": "groq/compound", "active": true, "context_window": 131072 },
                { "id": "llama-3.3-70b-versatile", "active": true, "context_window": 131072 },
                { "id": "meta-llama/llama-4-scout-17b-16e-instruct", "active": true, "context_window": 131072 },
                { "id": "meta-llama/llama-prompt-guard-2-86m", "active": true },
                { "id": "openai/gpt-oss-120b", "active": true, "context_window": 131072 },
                { "id": "openai/gpt-oss-safeguard-20b", "active": true },
                { "id": "qwen/qwen3-32b", "active": true, "context_window": 131072 },
                { "id": "whisper-large-v3-turbo", "active": true },
                { "id": "playai-tts", "active": true },
                { "id": "llama-guard-3-8b", "active": true },
                { "id": "retired-chat-model", "active": false }
            ]
        }),
    )]);
    let conn = connector_for(&[(Provider::Groq, srv.base_url.clone())]);
    let key = ApiKey::new("gsk_test_secret_12345");
    let models = rt()
        .block_on(conn.list_models(Provider::Groq, &key))
        .expect("list groq models");

    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "openai/gpt-oss-120b",
            "llama-3.3-70b-versatile",
            "meta-llama/llama-4-scout-17b-16e-instruct",
            "qwen/qwen3-32b",
        ]
    );
    assert!(!ids.contains(&"allam-2-7b"));
    assert!(!models[0].supports_vision);
    assert!(!models[1].supports_vision);
    assert!(models[2].supports_vision);

    let reqs = srv.take_requests();
    assert_eq!(
        reqs[0].headers.get("authorization").map(String::as_str),
        Some("Bearer gsk_test_secret_12345")
    );
}

#[test]
fn gemini_parses_tool_call_and_multi_tool_picks_first() {
    let srv = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "functionCall": { "name": "set_text", "args": { "element": 1, "text": "buy milk" } } },
                        { "functionCall": { "name": "finish", "args": { "success": true, "summary": "done" } } }
                    ]
                }
            }]
        }),
    )]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    let target = ProviderTarget::new(
        Provider::Gemini,
        "models/gemini-2.5-flash",
        ApiKey::new("test-key"),
    );
    let screen = sample_screen();
    let outline = vec!["Click text editor".to_string()];
    let log: Vec<String> = Vec::new();
    let turn = Turn {
        goal: "write buy milk",
        mode: Mode::Drive,
        outline: &outline,
        log: &log,
        screen: &screen,
        image: None,
    };
    let action = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect("action");
    assert_eq!(
        action,
        Action::SetText {
            element: 1,
            text: "buy milk".into()
        }
    );

    let reqs = srv.take_requests();
    let body: Value = serde_json::from_str(&reqs[0].body).unwrap();
    assert_eq!(body["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
    assert_eq!(reqs[0].path, "/models/gemini-2.5-flash:generateContent");
}

#[test]
fn groq_parses_tool_call_and_rejects_unknown_or_bad_args() {
    let srv = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{
                            "function": { "name": "scroll", "arguments": "{\"element\":1,\"direction\":\"down\"}" }
                        }]
                    }
                }]
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{
                            "function": { "name": "run_shell", "arguments": "{\"cmd\":\"whoami\"}" }
                        }]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Groq, srv.base_url.clone())]);
    let target = ProviderTarget::new(
        Provider::Groq,
        "llama-3.3-70b-versatile",
        ApiKey::new("gsk_abc123"),
    );
    let screen = sample_screen();
    let turn = Turn {
        goal: "scroll down",
        mode: Mode::Background,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };

    let action = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect("valid scroll");
    assert_eq!(
        action,
        Action::Scroll {
            element: 1,
            direction: Direction::Down
        }
    );

    let err = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect_err("unknown tool must fail");
    assert_eq!(err, ConnectorError::UnknownTool("run_shell".into()));

    let reqs = srv.take_requests();
    let body: Value = serde_json::from_str(&reqs[0].body).unwrap();
    assert_eq!(body["tool_choice"], "required");
    assert_eq!(body["parallel_tool_calls"], false);

    // Direct strict arg validation check (deny_unknown_fields).
    let extra = parse_action("click", json!({ "element": 1, "unexpected": true }));
    assert!(matches!(extra, Err(ConnectorError::InvalidArgs(_))));
}

#[test]
fn zero_tool_call_retries_once_then_succeeds_or_errors() {
    let srv = MockServer::start(vec![
        // Case 1: first plain text, retry returns tool call
        MockResponse::json(
            200,
            "OK",
            json!({ "choices": [{ "message": { "content": "I will click File." } }] }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "click", "arguments": "{\"element\":2}" } }]
                    }
                }]
            }),
        ),
        // Case 2: both plain text -> NoToolCall
        MockResponse::json(
            200,
            "OK",
            json!({ "choices": [{ "message": { "content": "No tool 1" } }] }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({ "choices": [{ "message": { "content": "No tool 2" } }] }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Groq, srv.base_url.clone())]);
    let target = ProviderTarget::new(Provider::Groq, "test-model", ApiKey::new("gsk_abc123"));
    let screen = sample_screen();
    let turn = Turn {
        goal: "open file menu",
        mode: Mode::Guide,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };

    let act = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect("retry succeeds");
    assert_eq!(
        act,
        Action::Click {
            element: 2,
            right: false,
            double: false
        }
    );

    let err = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect_err("double plain text errors");
    assert!(matches!(err, ConnectorError::NoToolCall(_)));
}

#[test]
fn invalid_api_key_returns_clear_error_and_redacts_secret() {
    let groq_secret = "gsk_super_secret_should_never_leak";
    let gem_secret = "AIzaSuperSecretShouldNeverLeak";
    let srv_groq = MockServer::start(vec![MockResponse::json(
        401,
        "Unauthorized",
        json!({ "error": { "message": format!("Invalid API Key: {groq_secret}") } }),
    )]);
    let srv_gem = MockServer::start(vec![MockResponse::json(
        400,
        "Bad Request",
        json!({ "error": { "message": format!("API key not valid: {gem_secret}") } }),
    )]);

    let conn = connector_for(&[
        (Provider::Groq, srv_groq.base_url.clone()),
        (Provider::Gemini, srv_gem.base_url.clone()),
    ]);
    let groq_key = ApiKey::new(groq_secret);
    let gem_key = ApiKey::new(gem_secret);

    assert_eq!(format!("{groq_key:?}"), "ApiKey([REDACTED])");

    let e1 = rt()
        .block_on(conn.test_key(Provider::Groq, &groq_key))
        .expect_err("groq 401");
    assert!(matches!(e1, ConnectorError::InvalidKey(_)));
    assert!(!e1.to_string().contains(groq_secret));

    let e2 = rt()
        .block_on(conn.test_key(Provider::Gemini, &gem_key))
        .expect_err("gemini 400 invalid key");
    assert!(matches!(e2, ConnectorError::InvalidKey(_)));
    assert!(!e2.to_string().contains(gem_secret));

    let e3 = rt()
        .block_on(conn.test_key(Provider::Gemini, &ApiKey::new("   ")))
        .expect_err("empty key");
    assert!(matches!(e3, ConnectorError::InvalidKey(_)));
}

#[test]
fn rate_limit_429_falls_back_from_gemini_to_groq() {
    let srv_gem = MockServer::start(vec![
        MockResponse::json_retry_after(json!({ "error": { "message": "Quota exceeded" } }), "12"),
        MockResponse::json_retry_after(json!({ "error": { "message": "Quota exceeded" } }), "12"),
    ]);
    let srv_groq = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({ "choices": [{ "message": { "content": "1. Click editor\n2. Type text" } }] }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "click", "arguments": "{\"element\":1}" } }]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[
        (Provider::Gemini, srv_gem.base_url.clone()),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);
    let primary = ProviderTarget::new(Provider::Gemini, "gemini-test", ApiKey::new("gem-key"));
    let backup = ProviderTarget::new(Provider::Groq, "groq-test", ApiKey::new("groq-key"));
    let mut planner = MultiProviderPlanner::new(conn, primary, Some(backup))
        .expect("planner")
        .with_prefer_fastest_text(false);

    let screen = sample_screen();
    let outline = planner.outline("type hello", &screen);
    assert_eq!(outline, vec!["Click editor", "Type text"]);

    let turn = Turn {
        goal: "type hello",
        mode: Mode::Drive,
        outline: &outline,
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = planner.next_action(&turn).expect("fallback succeeded");
    assert_eq!(
        action,
        Action::Click {
            element: 1,
            right: false,
            double: false
        }
    );
}

#[test]
fn token_budget_cap_trims_logs_values_and_elements() {
    let mut elements = Vec::new();
    for i in 1..=120u32 {
        elements.push(Element {
            id: i,
            key: format!("k{i}"),
            role: "edit".into(),
            name: format!("Field {i} {}", "Name".repeat(25)),
            value: Some("V".repeat(300)),
            enabled: true,
            is_password: false,
            ..Default::default()
        });
    }
    let screen = Snapshot {
        app: "bigapp.exe".into(),
        title: "Large Window".into(),
        elements,
        ..Default::default()
    };
    let log: Vec<String> = (1..=30)
        .map(|i| format!("LOG_ENTRY_{i}: {}", "x".repeat(300)))
        .collect();
    let outline = vec!["Inspect the form".into(), "Fill the target field".into()];
    let turn = Turn {
        goal: "submit the budget test",
        mode: Mode::Drive,
        outline: &outline,
        log: &log,
        screen: &screen,
        image: Some(&[1, 2, 3]),
    };

    let max_chars = max_user_message_chars(true);
    let msg = format_user_message(&turn, max_chars);
    assert!(msg.chars().count() <= max_chars);
    assert!(msg.contains("GOAL: submit the budget test"));
    assert!(msg.contains("MODE: Drive"));
    assert!(!msg.contains("LOG_ENTRY_1:"));
}

#[test]
fn chat_once_works_for_gemini_and_groq() {
    let srv_gem = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({ "candidates": [{ "content": { "parts": [{ "text": "hello from gemini" }] } }] }),
    )]);
    let srv_groq = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({ "choices": [{ "message": { "content": "hello from groq" } }] }),
    )]);
    let conn = connector_for(&[
        (Provider::Gemini, srv_gem.base_url.clone()),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);

    let r1 = rt()
        .block_on(conn.chat_once(Provider::Gemini, "gem-model", &ApiKey::new("k1"), "hi"))
        .expect("gemini chat");
    let r2 = rt()
        .block_on(conn.chat_once(Provider::Groq, "groq-model", &ApiKey::new("k2"), "hi"))
        .expect("groq chat");
    assert_eq!(r1, "hello from gemini");
    assert_eq!(r2, "hello from groq");
}

#[test]
fn all_14_tools_have_schemas_and_parse() {
    assert_eq!(TOOL_NAMES.len(), 14);
    assert_eq!(openai_tools_json().as_array().unwrap().len(), 14);
    assert_eq!(
        gemini_tools_json()[0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .len(),
        14
    );
    assert_eq!(
        parse_action("list_windows", json!({})).unwrap(),
        Action::ListWindows
    );
    assert_eq!(
        parse_action("screenshot", json!(null)).unwrap(),
        Action::Screenshot
    );
}

#[test]
fn http_404_maps_to_model_unavailable() {
    let srv = MockServer::start(vec![MockResponse::json(
        404,
        "Not Found",
        json!({
            "error": {
                "message": "This model models/gemini-2.5-flash is no longer available to new users."
            }
        }),
    )]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    let err = rt()
        .block_on(conn.chat_once(
            Provider::Gemini,
            "gemini-2.5-flash",
            &ApiKey::new("test-key"),
            "hi",
        ))
        .expect_err("404 must return ModelUnavailable");
    assert!(matches!(
        err,
        ConnectorError::ModelUnavailable {
            provider: Provider::Gemini,
            ..
        }
    ));
}

#[test]
fn gemini_429_limit_zero_maps_to_model_unavailable_while_normal_429_stays_rate_limited() {
    let srv = MockServer::start(vec![
        MockResponse::json(
            429,
            "Too Many Requests",
            json!({
                "error": {
                    "message": "Quota exceeded for metric: generate_content_free_tier_requests, limit: 0, model: gemini-4-carbon"
                }
            }),
        ),
        MockResponse::json_retry_after(
            json!({
                "error": {
                    "message": "Quota exceeded for metric: generate_content_free_tier_requests, limit: 15"
                }
            }),
            "20",
        ),
    ]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    let key = ApiKey::new("test-key");

    let e1 = rt()
        .block_on(conn.chat_once(Provider::Gemini, "gemini-4-carbon", &key, "hi"))
        .expect_err("limit: 0 must map to ModelUnavailable");
    match e1 {
        ConnectorError::ModelUnavailable { provider, message } => {
            assert_eq!(provider, Provider::Gemini);
            assert!(message.to_lowercase().contains("paid tier"));
        }
        other => panic!("expected ModelUnavailable, got {other:?}"),
    }

    let e2 = rt()
        .block_on(conn.chat_once(Provider::Gemini, "gemini-4-helium", &key, "hi"))
        .expect_err("normal 429 must map to RateLimited");
    assert!(matches!(
        e2,
        ConnectorError::RateLimited {
            provider: Provider::Gemini,
            retry_after_secs: Some(20),
            ..
        }
    ));
}

#[test]
fn gemini_ranks_free_tier_fast_families_ahead_of_paid_reasoning_tiers() {
    let srv = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "models": [
                {
                    "name": "models/gemini-4-argon",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-4-carbon",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-4-neon",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-4-hydrogen",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-4-helium",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-3.5-flash-lite",
                    "supportedGenerationMethods": ["generateContent"]
                }
            ]
        }),
    )]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    let models = rt()
        .block_on(conn.list_models(Provider::Gemini, &ApiKey::new("test-key")))
        .expect("list models");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "gemini-4-helium",
            "gemini-4-hydrogen",
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-4-argon",
            "gemini-3.5-flash-lite"
        ]
    );
}

#[test]
fn reqwest_root_cause_includes_tags_and_source_chain_and_scrubs_secret() {
    #[derive(Debug)]
    struct Inner(&'static str);
    impl std::fmt::Display for Inner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for Inner {}

    #[derive(Debug)]
    struct Outer(Inner);
    impl std::fmt::Display for Outer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("outer send error")
        }
    }
    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    let chain = format_error_chain(&Outer(Inner("tls handshake failed")));
    assert_eq!(chain, "outer send error -> tls handshake failed");

    // Verify real reqwest timeout tag + secret scrubbing.
    let secret = "AIzaSecretNeverPrintInNetworkErr";
    let srv_hang = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                thread::sleep(std::time::Duration::from_millis(300));
            }
        });
        format!("http://{addr}")
    };
    let err = rt().block_on(async {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(50))
            .build()
            .unwrap();
        client
            .get(format!("{srv_hang}/{secret}"))
            .send()
            .await
            .unwrap_err()
    });
    let formatted = format_reqwest_cause(&err, &ApiKey::new(secret));
    assert!(
        formatted.contains("[timeout"),
        "expected timeout tag in {formatted:?}"
    );
    assert!(
        !formatted.contains(secret),
        "secret leaked into {formatted:?}"
    );
}

#[test]
fn gemini_4_payload_sets_low_thinking_omits_temperature_and_sets_output_cap() {
    let srv = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({ "candidates": [{ "content": { "parts": [{ "text": "OK" }] } }] }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "functionCall": { "name": "click", "args": { "element": 2 } } }]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    let key = ApiKey::new("test-key");
    let reply = rt()
        .block_on(conn.chat_once(Provider::Gemini, "gemini-4-helium", &key, "hi"))
        .expect("gemini-4 chat");
    assert_eq!(reply, "OK");

    let target = ProviderTarget::new(Provider::Gemini, "gemini-4-helium", key);
    let screen = sample_screen();
    let turn = Turn {
        goal: "click file",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect("gemini-4 tool call");
    assert_eq!(
        action,
        Action::Click {
            element: 2,
            right: false,
            double: false
        }
    );

    let reqs = srv.take_requests();
    for req in reqs {
        let body: Value = serde_json::from_str(&req.body).unwrap();
        let cfg = &body["generationConfig"];
        assert_eq!(cfg["thinkingConfig"]["thinkingLevel"], "minimal");
        assert!(cfg.get("temperature").is_none());
        assert!(cfg["maxOutputTokens"].as_u64().unwrap() >= 2048);
    }
}

#[test]
fn gemini_low_latency_thinking_configs_and_400_fallback() {
    let srv = MockServer::start(vec![
        // 1) gemini-2.5-flash rejects thinkingBudget: 0 with HTTP 400 -> fallback retries once without thinkingConfig
        MockResponse::json(
            400,
            "Bad Request",
            json!({ "error": { "message": "thinkingConfig.thinkingBudget is not supported" } }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({ "candidates": [{ "content": { "parts": [{ "text": "ok-fallback" }] } }] }),
        ),
        // 2) gemini-4-hydrogen uses low
        MockResponse::json(
            200,
            "OK",
            json!({ "candidates": [{ "content": { "parts": [{ "text": "ok-h" }] } }] }),
        ),
        // 3) gemini-3.8-flash uses low
        MockResponse::json(
            200,
            "OK",
            json!({ "candidates": [{ "content": { "parts": [{ "text": "ok-38" }] } }] }),
        ),
        // 4) gemini-3.5-flash uses minimal
        MockResponse::json(
            200,
            "OK",
            json!({ "candidates": [{ "content": { "parts": [{ "text": "ok-35" }] } }] }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    // Clone reuses the underlying reqwest::Client connection pool.
    let reused = conn.clone();
    let key = ApiKey::new("test-key");

    let r1 = rt()
        .block_on(conn.chat_once(Provider::Gemini, "gemini-2.5-flash", &key, "hi"))
        .expect("2.5 fallback succeeds");
    assert_eq!(r1, "ok-fallback");

    assert_eq!(
        rt().block_on(reused.chat_once(Provider::Gemini, "gemini-4-hydrogen", &key, "hi"))
            .unwrap(),
        "ok-h"
    );
    assert_eq!(
        rt().block_on(reused.chat_once(Provider::Gemini, "gemini-3.8-flash", &key, "hi"))
            .unwrap(),
        "ok-38"
    );
    assert_eq!(
        rt().block_on(reused.chat_once(Provider::Gemini, "gemini-3.5-flash", &key, "hi"))
            .unwrap(),
        "ok-35"
    );

    let reqs = srv.take_requests();
    assert_eq!(reqs.len(), 5);
    let b0: Value = serde_json::from_str(&reqs[0].body).unwrap();
    let b1: Value = serde_json::from_str(&reqs[1].body).unwrap();
    let b2: Value = serde_json::from_str(&reqs[2].body).unwrap();
    let b3: Value = serde_json::from_str(&reqs[3].body).unwrap();
    let b4: Value = serde_json::from_str(&reqs[4].body).unwrap();
    assert_eq!(
        b0["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        0
    );
    assert!(b1["generationConfig"].get("thinkingConfig").is_none());
    assert_eq!(
        b2["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "low"
    );
    assert_eq!(
        b3["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "low"
    );
    assert_eq!(
        b4["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "minimal"
    );
}

#[test]
fn a11y_compressor_prunes_wrappers_dedups_text_and_prioritizes_dialogs() {
    let screen = Snapshot {
        app: "notepad.exe".into(),
        title: "Untitled - Notepad".into(),
        elements: vec![
            Element {
                id: 1,
                key: "k1".into(),
                role: "pane".into(),
                name: String::new(),
                value: None,
                enabled: true,
                is_password: false,
                ..Default::default()
            },
            Element {
                id: 2,
                key: "k2".into(),
                role: "custom".into(),
                name: "  ".into(),
                value: Some(String::new()),
                enabled: true,
                is_password: false,
                ..Default::default()
            },
            Element {
                id: 3,
                key: "k3".into(),
                role: "image".into(),
                name: String::new(),
                value: None,
                enabled: true,
                is_password: false,
                ..Default::default()
            },
            Element {
                id: 4,
                key: "k4".into(),
                role: "edit".into(),
                name: "Text editor".into(),
                value: Some(String::new()),
                enabled: true,
                is_password: false,
                ..Default::default()
            },
            Element {
                id: 5,
                key: "k5".into(),
                role: "text".into(),
                name: "Ln 1, Col 1".into(),
                value: None,
                enabled: true,
                is_password: false,
                ..Default::default()
            },
            Element {
                id: 6,
                key: "k6".into(),
                role: "text".into(),
                name: "Ln 1, Col 1".into(),
                value: None,
                enabled: true,
                is_password: false,
                ..Default::default()
            },
            Element {
                id: 7,
                key: "k7".into(),
                role: "edit".into(),
                name: "Password".into(),
                value: Some("should-stay-redacted".into()),
                enabled: true,
                is_password: true,
                ..Default::default()
            },
            Element {
                id: 8,
                key: "k8".into(),
                role: "menuitem".into(),
                name: "File".into(),
                value: None,
                enabled: true,
                is_password: false,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let turn = Turn {
        goal: "open File menu",
        mode: Mode::DryRun,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };

    let msg = format_user_message(&turn, 4000);
    // Boilerplate omitted when outline/log are empty and value is empty.
    assert!(!msg.contains("PLAN:"));
    assert!(!msg.contains("LOG:"));
    assert!(!msg.contains("= \"\""));
    assert!(!msg.contains("=\"\""));
    // Unnamed wrappers dropped.
    assert!(!msg.contains("[1] pane"));
    assert!(!msg.contains("[2] custom"));
    assert!(!msg.contains("[3] image"));
    // Consecutive static text deduplicated.
    assert!(msg.contains("[5] text \"Ln 1, Col 1\""));
    assert!(!msg.contains("[6] text \"Ln 1, Col 1\""));
    // Password field preserved without leaking value.
    assert!(msg.contains("[7] edit \"Password\""));
    assert!(!msg.contains("should-stay-redacted"));
    // Menuitem prioritized ahead of regular editor controls.
    let menu_pos = msg.find("[8] menuitem \"File\"").expect("menuitem present");
    let edit_pos = msg
        .find("[4] edit \"Text editor\"")
        .expect("editor present");
    assert!(menu_pos < edit_pos);
}

#[test]
fn gemini_parser_skips_thought_parts_for_text_and_tool_calls() {
    let srv = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "thought": true, "text": "internal chain of thought" },
                            { "text": "Final answer" }
                        ]
                    }
                }]
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "thought": true, "functionCall": { "name": "finish", "args": { "success": false, "summary": "wrong" } } },
                            { "functionCall": { "name": "click", "args": { "element": 1 } } }
                        ]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
    let key = ApiKey::new("test-key");

    let text = rt()
        .block_on(conn.chat_once(Provider::Gemini, "gemini-4-helium", &key, "hi"))
        .expect("text reply");
    assert_eq!(text, "Final answer");

    let target = ProviderTarget::new(Provider::Gemini, "gemini-4-helium", key);
    let screen = sample_screen();
    let turn = Turn {
        goal: "click editor",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect("tool call");
    assert_eq!(
        action,
        Action::Click {
            element: 1,
            right: false,
            double: false
        }
    );
}

#[test]
fn multi_provider_planner_falls_back_on_primary_network_failure() {
    // Bind and immediately drop a loopback listener so the port refuses connections fast.
    let dead_url = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}")
    };
    let srv_groq = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({ "choices": [{ "message": { "content": "1. Click File" } }] }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "click", "arguments": "{\"element\":2}" } }]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[
        (Provider::Gemini, dead_url),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);
    let primary = ProviderTarget::new(Provider::Gemini, "gemini-4-helium", ApiKey::new("k1"));
    let backup = ProviderTarget::new(Provider::Groq, "llama-3.3-70b-versatile", ApiKey::new("k2"));
    let mut planner = MultiProviderPlanner::new(conn, primary, Some(backup))
        .expect("planner")
        .with_prefer_fastest_text(false);

    let screen = sample_screen();
    let outline = planner.outline("open file", &screen);
    assert_eq!(outline, vec!["Click File"]);

    let turn = Turn {
        goal: "open file",
        mode: Mode::Drive,
        outline: &outline,
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = planner.next_action(&turn).expect("network fallback ok");
    assert_eq!(
        action,
        Action::Click {
            element: 2,
            right: false,
            double: false
        }
    );
}

#[test]
fn mode_filtered_tool_schemas_guide_excludes_mutating_tools() {
    use crate::prompt::{
        gemini_tools_json_for_mode, openai_tools_json_for_mode, tool_specs_for_mode,
    };

    let guide_names: Vec<&str> = tool_specs_for_mode(Mode::Guide)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(
        guide_names,
        vec![
            "list_windows",
            "wait_for",
            "screenshot",
            "point_at",
            "ask_user",
            "finish"
        ]
    );
    for forbidden in ["click", "set_text", "press_keys", "scroll", "click_point"] {
        assert!(!guide_names.contains(&forbidden));
    }

    let oa = openai_tools_json_for_mode(Mode::Guide);
    let oa_names: Vec<&str> = oa
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(oa_names, guide_names);

    let gm = gemini_tools_json_for_mode(Mode::Guide);
    let gm_names: Vec<&str> = gm[0]["functionDeclarations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(gm_names, guide_names);

    // Background allows set_text/scroll/click but excludes press_keys/click_point.
    let bg_names: Vec<&str> = tool_specs_for_mode(Mode::Background)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(bg_names.contains(&"click"));
    assert!(bg_names.contains(&"set_text"));
    assert!(!bg_names.contains(&"press_keys"));
    assert!(!bg_names.contains(&"click_point"));

    // Guide prompt explicitly reminds model it can only point.
    let screen = sample_screen();
    let turn = Turn {
        goal: "write hello in notepad",
        mode: Mode::Guide,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let msg = format_user_message(&turn, max_user_message_chars(false));
    assert!(msg.contains("MODE: Guide"));
    assert!(msg.contains("only point with point_at"));
}

#[test]
fn multi_provider_planner_fast_fail_timeout_and_attempt_summary() {
    use crate::connector::{PRIMARY_TIMEOUT_WITH_BACKUP, SINGLE_PROVIDER_TIMEOUT};
    use std::time::Duration;

    // Verify configured default timeouts: 8s with backup, 30s single-provider.
    let dummy_conn = connector_for(&[]);
    let p_single = MultiProviderPlanner::new(
        dummy_conn.clone(),
        ProviderTarget::new(Provider::Gemini, "gemini-4-helium", ApiKey::new("k1")),
        None,
    )
    .expect("single planner");
    assert_eq!(p_single.primary_timeout(), Duration::from_secs(30));
    assert_eq!(p_single.primary_timeout(), SINGLE_PROVIDER_TIMEOUT);

    let p_with_backup = MultiProviderPlanner::new(
        dummy_conn,
        ProviderTarget::new(Provider::Gemini, "gemini-4-helium", ApiKey::new("k1")),
        Some(ProviderTarget::new(
            Provider::Groq,
            "llama-3.3-70b-versatile",
            ApiKey::new("k2"),
        )),
    )
    .expect("backup planner");
    assert_eq!(p_with_backup.primary_timeout(), Duration::from_secs(8));
    assert_eq!(p_with_backup.primary_timeout(), PRIMARY_TIMEOUT_WITH_BACKUP);
    assert_eq!(p_with_backup.backup_timeout(), SINGLE_PROVIDER_TIMEOUT);

    // Simulate a stalled primary server that sleeps longer than the per-attempt timeout.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind slow server");
    let slow_addr = listener.local_addr().unwrap();
    let slow_handle = thread::spawn(move || {
        if let Ok((_stream, _)) = listener.accept() {
            thread::sleep(Duration::from_millis(600));
        }
    });

    let srv_groq = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "choices": [{
                "message": {
                    "tool_calls": [{ "function": { "name": "point_at", "arguments": "{\"element\":1,\"label\":\"Type hello\"}" } }]
                }
            }]
        }),
    )]);

    let conn = connector_for(&[
        (Provider::Gemini, format!("http://{slow_addr}")),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);
    let mut planner = MultiProviderPlanner::with_timeouts(
        conn,
        ProviderTarget::new(Provider::Gemini, "gemini-4-helium", ApiKey::new("k1")),
        Some(ProviderTarget::new(
            Provider::Groq,
            "llama-3.3-70b-versatile",
            ApiKey::new("k2"),
        )),
        Duration::from_millis(150),
        Duration::from_secs(5),
    )
    .expect("timeout planner")
    .with_prefer_fastest_text(false);

    let screen = sample_screen();
    let turn = Turn {
        goal: "write hello in notepad",
        mode: Mode::Guide,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = planner.next_action(&turn).expect("timeout fallback ok");
    assert_eq!(
        action,
        Action::PointAt {
            element: 1,
            label: "Type hello".into()
        }
    );

    let summary = planner.last_attempt_summary().expect("attempt summary");
    assert!(
        summary.contains("gemini/gemini-4-helium timeout"),
        "unexpected summary: {summary}"
    );
    assert!(
        summary.contains("-> groq/llama-3.3-70b-versatile ok"),
        "unexpected summary: {summary}"
    );

    // Ensure the backup request only exposed Guide-mode tools.
    let reqs = srv_groq.take_requests();
    assert_eq!(reqs.len(), 1);
    let body: Value = serde_json::from_str(&reqs[0].body).unwrap();
    let sent_tools: Vec<&str> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["function"]["name"].as_str().unwrap())
        .collect();
    assert!(!sent_tools.contains(&"click"));
    assert!(!sent_tools.contains(&"set_text"));
    assert!(sent_tools.contains(&"point_at"));

    let _ = slow_handle.join();
}

#[test]
fn vision_model_routing_switches_only_when_image_is_present() {
    let srv_gemini = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "functionCall": { "name": "screenshot", "args": {} } }]
                    }
                }]
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "functionCall": { "name": "click_point", "args": { "x": 120, "y": 240 } } }]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Gemini, srv_gemini.base_url.clone())]);
    let target = ProviderTarget::new(Provider::Gemini, "planner-text-model", ApiKey::new("k1"))
        .with_vision_model(Some("vision-multimodal-model".into()));
    assert_eq!(target.model_for_turn(false), "planner-text-model");
    assert_eq!(target.model_for_turn(true), "vision-multimodal-model");

    let mut planner = MultiProviderPlanner::new(conn, target, None).expect("planner");
    let screen = sample_screen();

    // Turn 1: no image -> planner-text-model
    let turn_text = Turn {
        goal: "inspect canvas",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    assert_eq!(planner.next_action(&turn_text).unwrap(), Action::Screenshot);
    assert!(planner
        .last_attempt_summary()
        .unwrap()
        .contains("gemini/planner-text-model ok"));

    // Turn 2: image attached -> vision-multimodal-model
    let fake_png = [137u8, 80, 78, 71];
    let turn_img = Turn {
        goal: "click center",
        mode: Mode::Drive,
        outline: &[],
        log: &["OK: screenshot attached".into()],
        screen: &screen,
        image: Some(&fake_png),
    };
    assert_eq!(
        planner.next_action(&turn_img).unwrap(),
        Action::ClickPoint { x: 120, y: 240 }
    );
    assert!(planner
        .last_attempt_summary()
        .unwrap()
        .contains("gemini/vision-multimodal-model ok"));

    let reqs = srv_gemini.take_requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].path.contains("/models/planner-text-model:"));
    assert!(reqs[1].path.contains("/models/vision-multimodal-model:"));
}

#[test]
fn multi_step_failover_on_model_unavailable_does_not_duplicate_actions() {
    use exec_core::engine::{run, Backend, Human, TaskResult};
    use exec_core::policy::Config as PolicyConfig;
    use exec_core::types::Outcome;
    use std::sync::atomic::AtomicBool;

    let srv_gemini = MockServer::start(vec![
        // Step 1 succeeds on Gemini
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "functionCall": { "name": "click", "args": { "element": 1 } } }]
                    }
                }]
            }),
        ),
        // Step 2 returns 404 ModelUnavailable -> must fail over to Groq cleanly
        MockResponse::json(
            404,
            "Not Found",
            json!({ "error": { "message": "model not found" } }),
        ),
    ]);
    let srv_groq = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "choices": [{
                "message": {
                    "tool_calls": [{ "function": { "name": "finish", "arguments": "{\"success\":true,\"summary\":\"done via backup\"}" } }]
                }
            }]
        }),
    )]);

    let conn = connector_for(&[
        (Provider::Gemini, srv_gemini.base_url.clone()),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);
    let mut planner = MultiProviderPlanner::new(
        conn,
        ProviderTarget::new(Provider::Gemini, "gemini-primary", ApiKey::new("k1")),
        Some(ProviderTarget::new(
            Provider::Groq,
            "groq-backup",
            ApiKey::new("k2"),
        )),
    )
    .expect("planner")
    .with_prefer_fastest_text(false);

    struct CountingBackend {
        screen: Snapshot,
        performed: Vec<Action>,
    }
    impl Backend for CountingBackend {
        fn observe(&mut self) -> Result<Snapshot, String> {
            Ok(self.screen.clone())
        }
        fn perform(&mut self, a: &Action, _: &Snapshot, _: Mode, _: &AtomicBool) -> Outcome {
            self.performed.push(a.clone());
            Outcome::Done("clicked once".into())
        }
    }
    struct NoopHuman(Vec<Option<String>>);
    impl Human for NoopHuman {
        fn approve(&mut self, _: &str, _: &str) -> bool {
            false
        }
        fn ask(&mut self, _: &str) -> Option<String> {
            None
        }
        fn notify(&mut self, _: &str) {}
        fn on_step_metrics(&mut self, m: exec_core::engine::StepMetrics) {
            self.0.push(m.attempt_summary);
        }
    }

    let mut backend = CountingBackend {
        screen: sample_screen(),
        performed: Vec::new(),
    };
    let mut human = NoopHuman(Vec::new());
    let result = run(
        "click once then finish",
        Mode::Drive,
        &mut backend,
        &mut planner,
        &mut human,
        &PolicyConfig::default(),
        &AtomicBool::new(false),
    );
    assert_eq!(result, TaskResult::Done("done via backup".into()));
    // Action from step 1 ran EXACTLY once — failover never re-executed it.
    assert_eq!(backend.performed.len(), 1);
    assert_eq!(
        backend.performed[0],
        Action::Click {
            element: 1,
            right: false,
            double: false
        }
    );
    assert_eq!(human.0.len(), 2);
    assert!(human.0[0]
        .as_deref()
        .unwrap()
        .contains("gemini/gemini-primary ok"));
    assert!(human.0[1]
        .as_deref()
        .unwrap()
        .contains("gemini/gemini-primary unavailable"));
    assert!(human.0[1]
        .as_deref()
        .unwrap()
        .contains("-> groq/groq-backup ok"));
}

#[test]
fn parse_action_normalizes_safe_quirks_and_last_result_is_highlighted() {
    // Stringified int + null optional booleans normalize safely.
    assert_eq!(
        parse_action(
            "click",
            json!({ "element": "3", "right": null, "double": "false" })
        )
        .unwrap(),
        Action::Click {
            element: 3,
            right: false,
            double: false
        }
    );
    assert_eq!(
        parse_action("click_point", json!({ "x": "120", "y": "45" })).unwrap(),
        Action::ClickPoint { x: 120, y: 45 }
    );
    assert_eq!(
        parse_action("finish", json!({ "success": "true", "summary": "done" })).unwrap(),
        Action::Finish {
            success: true,
            summary: "done".into()
        }
    );
    // Unknown tools and extra unknown fields are still rejected.
    assert!(matches!(
        parse_action("run_shell", json!({ "cmd": "dir" })),
        Err(ConnectorError::UnknownTool(_))
    ));
    assert!(matches!(
        parse_action("click", json!({ "element": 1, "extra": true })),
        Err(ConnectorError::InvalidArgs(_))
    ));

    // LAST RESULT highlights the most recent log entry without dropping it first.
    let screen = sample_screen();
    let logs = vec![
        "OK: step 1".to_string(),
        "OK: step 2".to_string(),
        "NO CHANGE: click button \"Next\" in app.exe".to_string(),
    ];
    let turn = Turn {
        goal: "finish flow",
        mode: Mode::Drive,
        outline: &[],
        log: &logs,
        screen: &screen,
        image: None,
    };
    let msg = format_user_message(&turn, 4000);
    assert!(msg.contains("LAST RESULT: NO CHANGE: click button \"Next\" in app.exe"));
    assert!(msg.contains("OK: step 1"));
    assert!(msg.contains("OK: step 2"));
}

#[test]
fn http_503_failover_and_circuit_breaker_skips_cooling_down_targets() {
    let srv_gemini = MockServer::start(vec![MockResponse::json(
        503,
        "Service Unavailable",
        json!({ "error": { "message": "model overloaded" } }),
    )]);
    let srv_groq = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "click", "arguments": "{\"element\":1}" } }]
                    }
                }]
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "finish", "arguments": "{\"success\":true,\"summary\":\"fast\"}" } }]
                    }
                }]
            }),
        ),
    ]);

    let conn = connector_for(&[
        (Provider::Gemini, srv_gemini.base_url.clone()),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);
    // Verify 500/502/503/504/529 map to ServiceUnavailable via 503 on step 1.
    let mut planner = MultiProviderPlanner::new(
        conn.clone(),
        ProviderTarget::new(Provider::Gemini, "gemini-4-helium", ApiKey::new("k1")),
        Some(ProviderTarget::new(
            Provider::Groq,
            "openai/gpt-oss-120b",
            ApiKey::new("k2"),
        )),
    )
    .expect("planner")
    .with_prefer_fastest_text(false);

    let screen = sample_screen();
    let turn = Turn {
        goal: "click button",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };

    // Turn 1: Gemini returns 503 -> fails over immediately to Groq AND opens Gemini breaker.
    let a1 = planner.next_action(&turn).expect("503 failover ok");
    assert_eq!(
        a1,
        Action::Click {
            element: 1,
            right: false,
            double: false
        }
    );
    let s1 = planner.last_attempt_summary().unwrap();
    assert!(s1.contains("gemini/gemini-4-helium 503"), "got: {s1}");
    assert!(s1.contains("groq/openai/gpt-oss-120b ok"), "got: {s1}");
    assert!(conn
        .circuit_breaker()
        .is_open(Provider::Gemini, "gemini-4-helium"));

    // Turn 2: Gemini MUST be skipped immediately (0 ms) with zero new HTTP request sent.
    let a2 = planner.next_action(&turn).expect("cooldown skip ok");
    assert_eq!(
        a2,
        Action::Finish {
            success: true,
            summary: "fast".into()
        }
    );
    let s2 = planner.last_attempt_summary().unwrap();
    assert!(
        s2.contains("gemini/gemini-4-helium skipped(cd"),
        "got: {s2}"
    );
    assert_eq!(srv_gemini.take_requests().len(), 1);
    assert_eq!(srv_groq.take_requests().len(), 2);

    // Also verify all 500/502/504/529 statuses classify as ServiceUnavailable.
    for (status, reason) in [
        (500, "Internal Server Error"),
        (502, "Bad Gateway"),
        (504, "Gateway Timeout"),
        (529, "Overloaded"),
    ] {
        let srv = MockServer::start(vec![MockResponse::json(
            status,
            reason,
            json!({ "error": { "message": reason } }),
        )]);
        let c = connector_for(&[(Provider::Gemini, srv.base_url.clone())]);
        let err = rt()
            .block_on(c.chat_once(Provider::Gemini, "gemini-4-helium", &ApiKey::new("k"), "hi"))
            .unwrap_err();
        assert!(
            matches!(
                err,
                ConnectorError::ServiceUnavailable {
                    provider: Provider::Gemini,
                    status: s,
                    ..
                } if s == status
            ),
            "expected ServiceUnavailable({status}), got {err:?}"
        );
    }
}

#[test]
fn short_retry_after_parser_and_single_retry_succeeds() {
    use crate::providers::parse_retry_after_duration;
    use std::time::Duration;

    assert_eq!(
        parse_retry_after_duration(Some("2"), ""),
        Some(Duration::from_secs(2))
    );
    assert_eq!(
        parse_retry_after_duration(Some("1.5"), ""),
        Some(Duration::from_millis(1500))
    );
    assert_eq!(
        parse_retry_after_duration(
            None,
            "Rate limit reached on tokens per min (TPM). Please try again in 1.7025s."
        ),
        Some(Duration::from_millis(1703))
    );
    assert_eq!(
        parse_retry_after_duration(None, "Please try again in 250ms"),
        Some(Duration::from_millis(250))
    );
    assert_eq!(parse_retry_after_duration(None, "quota exceeded"), None);

    // End-to-end: single candidate returns 429 "try again in 120ms", planner sleeps and retries once.
    let srv_groq = MockServer::start(vec![
        MockResponse::json(
            429,
            "Too Many Requests",
            json!({
                "error": {
                    "message": "Rate limit reached. Please try again in 120ms."
                }
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "list_windows", "arguments": "{}" } }]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Groq, srv_groq.base_url.clone())]);
    let mut planner = MultiProviderPlanner::new(
        conn,
        ProviderTarget::new(Provider::Groq, "openai/gpt-oss-120b", ApiKey::new("k")),
        None,
    )
    .expect("planner");

    let screen = sample_screen();
    let turn = Turn {
        goal: "list windows",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = planner
        .next_action(&turn)
        .expect("short Retry-After retry succeeds");
    assert_eq!(action, Action::ListWindows);
    let summary = planner.last_attempt_summary().unwrap();
    assert!(summary.contains("retry_wait 120ms"), "got: {summary}");
    assert_eq!(srv_groq.take_requests().len(), 2);
}

#[test]
fn fast_text_routing_and_vision_safe_fallback_never_send_image_array_to_text_only_model() {
    use crate::providers::SCREENSHOT_OMITTED_NOTE;
    use crate::types::ModelInfo;

    let srv_gemini = MockServer::start(vec![
        // Vision turn: primary gemini-4-helium returns 503 -> tries gemini-4-hydrogen (vision)
        MockResponse::json(
            503,
            "Service Unavailable",
            json!({ "error": { "message": "overloaded" } }),
        ),
        // Vision turn: gemini-4-hydrogen returns 429 -> must fall back to text-only Groq as STRING
        MockResponse::json(
            429,
            "Too Many Requests",
            json!({ "error": { "message": "quota hit" } }),
        ),
    ]);
    let srv_groq = MockServer::start(vec![
        // Text-only turn: Groq MUST run first (prefer_fastest_text default ON)
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "click", "arguments": "{\"element\":1}" } }]
                    }
                }]
            }),
        ),
        // Vision fallback turn: Groq text-only MUST receive string content + omitted note!
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "ask_user", "arguments": "{\"question\":\"Where is the button?\"}" } }]
                    }
                }]
            }),
        ),
    ]);

    let conn = connector_for(&[
        (Provider::Gemini, srv_gemini.base_url.clone()),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);
    let gemini_target = ProviderTarget::new(Provider::Gemini, "gemini-4-helium", ApiKey::new("k1"))
        .with_supports_vision(true)
        .with_fallback_models(vec![
            ModelInfo {
                id: "gemini-4-helium".into(),
                display_name: "Gemini 4 Helium".into(),
                supports_vision: true,
                context_window: None,
            },
            ModelInfo {
                id: "gemini-4-hydrogen".into(),
                display_name: "Gemini 4 Hydrogen".into(),
                supports_vision: true,
                context_window: None,
            },
        ]);
    let groq_target = ProviderTarget::new(Provider::Groq, "openai/gpt-oss-120b", ApiKey::new("k2"))
        .with_supports_vision(false);

    let mut planner =
        MultiProviderPlanner::new(conn, gemini_target, Some(groq_target)).expect("planner");
    let screen = sample_screen();

    // 1) Text-only turn routes to Groq FIRST (~500 ms) without hitting Gemini.
    let text_turn = Turn {
        goal: "click button",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    assert_eq!(
        planner.next_action(&text_turn).unwrap(),
        Action::Click {
            element: 1,
            right: false,
            double: false
        }
    );
    assert!(planner
        .last_attempt_summary()
        .unwrap()
        .starts_with("groq/openai/gpt-oss-120b ok"));

    // 2) Vision turn tries BOTH Gemini vision models BEFORE falling back to text-only Groq.
    let fake_png = [137u8, 80, 78, 71, 13, 10, 26, 10];
    let vision_turn = Turn {
        goal: "click center",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: Some(&fake_png),
    };
    assert_eq!(
        planner.next_action(&vision_turn).unwrap(),
        Action::AskUser {
            question: "Where is the button?".into()
        }
    );
    let summary = planner.last_attempt_summary().unwrap();
    assert!(
        summary.contains("gemini/gemini-4-helium 503"),
        "got: {summary}"
    );
    assert!(
        summary.contains("gemini/gemini-4-hydrogen 429"),
        "got: {summary}"
    );
    assert!(
        summary.contains("groq/openai/gpt-oss-120b ok(text-only)"),
        "got: {summary}"
    );

    // Inspect exact Groq request body: messages[1].content MUST be a JSON string (never an array!).
    let groq_reqs = srv_groq.take_requests();
    assert_eq!(groq_reqs.len(), 2);
    let body: Value = serde_json::from_str(&groq_reqs[1].body).expect("valid json");
    let content = &body["messages"][1]["content"];
    assert!(
        content.is_string(),
        "text-only Groq received non-string content: {content}"
    );
    assert!(content.as_str().unwrap().contains(SCREENSHOT_OMITTED_NOTE));
}

#[test]
fn nvidia_nim_model_filtering_vision_flagging_and_404_403_model_unavailable() {
    let srv_nim = MockServer::start(vec![
        // 1) /models live filtering
        MockResponse::json(
            200,
            "OK",
            json!({
                "data": [
                    { "id": "nvidia/nv-embedqa-e5-v5" },
                    { "id": "nvidia/llama-3.2-nv-rerankqa-1b-v2" },
                    { "id": "nvidia/llama-3.1-nemoguard-8b-content-safety" },
                    { "id": "nvidia/parakeet-ctc-1.1b-asr" },
                    { "id": "black-forest-labs/flux.1-dev" },
                    { "id": "stabilityai/stable-diffusion-xl" },
                    { "id": "meta/llama-3.3-70b-instruct" },
                    { "id": "qwen/qwen2.5-vl-7b-instruct" },
                    { "id": "meta/llama-3.2-11b-vision-instruct" },
                    { "id": "nvidia/nemotron-multimodal-1" }
                ]
            }),
        ),
        // 2) /models 403 -> still InvalidKey (bad API key)
        MockResponse::json(
            403,
            "Forbidden",
            json!({ "error": { "message": "Authorization failed" } }),
        ),
        // 3) /chat/completions 404 "Function not found for account" -> ModelUnavailable
        MockResponse::json(
            404,
            "Not Found",
            json!({ "detail": "Function not found for account" }),
        ),
        // 4) /chat/completions 403 on specific model -> ModelUnavailable
        MockResponse::json(
            403,
            "Forbidden",
            json!({ "error": { "message": "Model not enabled for account" } }),
        ),
    ]);
    let conn = connector_for(&[(Provider::NvidiaNim, srv_nim.base_url.clone())]);
    let key = ApiKey::new("nvapi-test-123456");

    let models = rt()
        .block_on(conn.list_models(Provider::NvidiaNim, &key))
        .expect("NIM models ok");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "meta/llama-3.3-70b-instruct",
            "meta/llama-3.2-11b-vision-instruct",
            "nvidia/nemotron-multimodal-1",
            "qwen/qwen2.5-vl-7b-instruct",
        ]
    );
    assert!(!models[0].supports_vision);
    assert!(models[1].supports_vision);
    assert!(models[2].supports_vision);
    assert!(models[3].supports_vision);

    // /models returning 403 stays InvalidKey.
    assert!(matches!(
        rt().block_on(conn.list_models(Provider::NvidiaNim, &key)),
        Err(ConnectorError::InvalidKey(_))
    ));

    // /chat/completions returning 404 or 403 on NIM models classifies as ModelUnavailable
    // and gets permanently disabled when run through MultiProviderPlanner.
    assert!(matches!(
        rt().block_on(conn.chat_once(Provider::NvidiaNim, "bad/model-404", &key, "hi")),
        Err(ConnectorError::ModelUnavailable {
            provider: Provider::NvidiaNim,
            ..
        })
    ));
    assert!(matches!(
        rt().block_on(conn.chat_once(Provider::NvidiaNim, "bad/model-403", &key, "hi")),
        Err(ConnectorError::ModelUnavailable {
            provider: Provider::NvidiaNim,
            ..
        })
    ));

    let srv_nim_failover = MockServer::start(vec![
        MockResponse::json(
            403,
            "Forbidden",
            json!({ "error": { "message": "Function not enabled" } }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "list_windows", "arguments": "{}" } }]
                    }
                }]
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "list_windows", "arguments": "{}" } }]
                    }
                }]
            }),
        ),
    ]);
    let conn2 = connector_for(&[(Provider::NvidiaNim, srv_nim_failover.base_url.clone())]);
    let target = ProviderTarget::new(Provider::NvidiaNim, "restricted/model", key.clone())
        .with_fallback_models(vec![crate::types::ModelInfo {
            id: "meta/llama-3.3-70b-instruct".into(),
            display_name: "meta/llama-3.3-70b-instruct".into(),
            supports_vision: false,
            context_window: None,
        }]);
    let mut planner = MultiProviderPlanner::new(conn2.clone(), target, None).unwrap();
    let screen = sample_screen();
    let turn = Turn {
        goal: "list windows",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    assert_eq!(planner.next_action(&turn).unwrap(), Action::ListWindows);
    assert!(conn2
        .circuit_breaker()
        .is_permanently_disabled(Provider::NvidiaNim, "restricted/model"));
    assert_eq!(planner.next_action(&turn).unwrap(), Action::ListWindows);
    assert!(planner
        .last_attempt_summary()
        .unwrap()
        .contains("skipped(disabled)"));
}

#[test]
fn groq_allam_exclusion_tool_unsupported_disable_and_malformed_tool_failover() {
    let srv_groq = MockServer::start(vec![
        // 1) /models excludes allam-*
        MockResponse::json(
            200,
            "OK",
            json!({
                "data": [
                    { "id": "allam-2-7b", "active": true },
                    { "id": "openai/gpt-oss-120b", "active": true },
                    { "id": "openai/gpt-oss-20b", "active": true }
                ]
            }),
        ),
        // 2) Turn 1: model A returns HTTP 400 "tool calling" is not supported -> disabled permanently
        MockResponse::json(
            400,
            "Bad Request",
            json!({
                "error": {
                    "message": "\"tool calling\" is not supported with this model"
                }
            }),
        ),
        // 3) Turn 1: model B returns HTTP 400 Tool call validation failed (functions/finish) -> failover
        MockResponse::json(
            400,
            "Bad Request",
            json!({
                "error": {
                    "message": "Tool call validation failed: attempted to call tool 'functions/finish' which was not in request.tools"
                }
            }),
        ),
        // 4) Turn 1: model C succeeds!
        MockResponse::json(
            200,
            "OK",
            json!({
                "choices": [{
                    "message": {
                        "tool_calls": [{ "function": { "name": "finish", "arguments": "{\"success\":true,\"summary\":\"recovered\"}" } }]
                    }
                }]
            }),
        ),
    ]);

    let conn = connector_for(&[(Provider::Groq, srv_groq.base_url.clone())]);
    let key = ApiKey::new("gsk-test-123456");

    let models = rt()
        .block_on(conn.list_models(Provider::Groq, &key))
        .expect("Groq models ok");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert!(!ids.contains(&"allam-2-7b"));
    assert!(ids.contains(&"openai/gpt-oss-120b"));
    assert!(ids.contains(&"openai/gpt-oss-20b"));

    let target =
        ProviderTarget::new(Provider::Groq, "no-tools-model", key).with_fallback_models(vec![
            crate::types::ModelInfo {
                id: "openai/gpt-oss-20b".into(),
                display_name: "gpt-oss-20b".into(),
                supports_vision: false,
                context_window: None,
            },
            crate::types::ModelInfo {
                id: "openai/gpt-oss-120b".into(),
                display_name: "gpt-oss-120b".into(),
                supports_vision: false,
                context_window: None,
            },
        ]);
    let mut planner = MultiProviderPlanner::new(conn.clone(), target, None)
        .unwrap()
        .with_prefer_fastest_text(false);
    let screen = sample_screen();
    let turn = Turn {
        goal: "finish task",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    assert_eq!(
        planner.next_action(&turn).unwrap(),
        Action::Finish {
            success: true,
            summary: "recovered".into()
        }
    );
    assert!(conn
        .circuit_breaker()
        .is_permanently_disabled(Provider::Groq, "no-tools-model"));
    assert!(!conn
        .circuit_breaker()
        .is_permanently_disabled(Provider::Groq, "openai/gpt-oss-20b"));
    let summary = planner.last_attempt_summary().unwrap();
    assert!(
        summary.contains("no-tools-model unavailable"),
        "got: {summary}"
    );
    assert!(
        summary.contains("openai/gpt-oss-20b malformed_tool"),
        "got: {summary}"
    );
    assert!(summary.contains("openai/gpt-oss-120b ok"), "got: {summary}");
}

#[test]
fn short_all_target_cooldown_waits_and_daily_quota_sidelines_long() {
    use crate::connector::{is_daily_quota_error, DAILY_QUOTA_COOLDOWN};
    use std::time::Duration;

    // Daily quota classification checks both text and Retry-After > 10 minutes.
    assert!(is_daily_quota_error(&ConnectorError::RateLimited {
        provider: Provider::Gemini,
        retry_after_secs: None,
        retry_after_ms: None,
        message: "Quota exceeded for requests per day".into(),
    }));
    assert!(is_daily_quota_error(&ConnectorError::RateLimited {
        provider: Provider::Gemini,
        retry_after_secs: Some(720),
        retry_after_ms: Some(720_000),
        message: "rate limited".into(),
    }));
    assert!(!is_daily_quota_error(&ConnectorError::RateLimited {
        provider: Provider::Groq,
        retry_after_secs: Some(2),
        retry_after_ms: Some(2_000),
        message: "TPM limit reached".into(),
    }));

    // Daily quota trips long cooldown (> 300s cap), while short pre-existing cooldown (<= 10s)
    // is waited out and retried cleanly without crashing.
    let srv_gem = MockServer::start(vec![MockResponse::json(
        429,
        "Too Many Requests",
        json!({ "error": { "message": "Quota exceeded: 20 requests per day" } }),
    )]);
    let srv_groq = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "choices": [{
                "message": {
                    "tool_calls": [{ "function": { "name": "list_windows", "arguments": "{}" } }]
                }
            }]
        }),
    )]);

    let conn = connector_for(&[
        (Provider::Gemini, srv_gem.base_url.clone()),
        (Provider::Groq, srv_groq.base_url.clone()),
    ]);
    // Pre-trip Groq on a short 180ms cooldown (simulating Tasks 9 & 10 with 2s left).
    conn.circuit_breaker().trip(
        Provider::Groq,
        "openai/gpt-oss-120b",
        Duration::from_millis(180),
    );

    let mut planner = MultiProviderPlanner::new(
        conn.clone(),
        ProviderTarget::new(Provider::Gemini, "gemini-4-helium", ApiKey::new("k1")),
        Some(ProviderTarget::new(
            Provider::Groq,
            "openai/gpt-oss-120b",
            ApiKey::new("k2"),
        )),
    )
    .unwrap()
    .with_prefer_fastest_text(false);

    let screen = sample_screen();
    let turn = Turn {
        goal: "list windows",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = planner
        .next_action(&turn)
        .expect("should sleep out short cooldown and succeed");
    assert_eq!(action, Action::ListWindows);

    // Gemini daily quota must be on long cooldown (> 30 min remaining).
    let gem_rem = conn
        .circuit_breaker()
        .remaining(Provider::Gemini, "gemini-4-helium")
        .expect("gemini should be on daily cooldown");
    assert!(
        gem_rem > Duration::from_secs(1800) && gem_rem <= DAILY_QUOTA_COOLDOWN,
        "unexpected gemini daily cooldown: {gem_rem:?}"
    );
}

#[test]
fn dry_run_excludes_ask_user_and_prompt_overhead_stays_compact() {
    use crate::prompt::{
        estimate_tokens, gemini_tools_json_for_mode, openai_tools_json_for_mode,
        tool_specs_for_mode, SYSTEM_PROMPT,
    };

    let dry_names: Vec<&str> = tool_specs_for_mode(Mode::DryRun)
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(!dry_names.contains(&"ask_user"));
    assert!(dry_names.contains(&"click"));
    assert!(dry_names.contains(&"set_text"));

    let dry_openai = openai_tools_json_for_mode(Mode::DryRun);
    assert!(!dry_openai.to_string().contains("\"ask_user\""));
    let dry_gemini = gemini_tools_json_for_mode(Mode::DryRun);
    assert!(!dry_gemini.to_string().contains("\"ask_user\""));

    let screen = sample_screen();
    let turn = Turn {
        goal: "inspect active window",
        mode: Mode::DryRun,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let msg = format_user_message(&turn, 4_000);
    assert!(msg.contains("DryRun executes nothing"));

    // Prompt + tool schemas + compact screen should stay well under Groq's 1,400-token target.
    let full_tools_str = openai_tools_json_for_mode(Mode::Drive).to_string();
    let overhead_tokens = estimate_tokens(SYSTEM_PROMPT) + estimate_tokens(&full_tools_str);
    assert!(
        overhead_tokens < 1_000,
        "system + tool schema overhead grew too large: {overhead_tokens} tokens"
    );
    assert!(SYSTEM_PROMPT.contains("inspect SCREEN"));
}

#[test]
fn groq_rate_limit_headers_parsed_and_preemptively_skip_before_429() {
    use crate::quota::{parse_reset_duration, HeadroomVerdict};
    use std::time::Duration;

    assert_eq!(
        parse_reset_duration("6.5s"),
        Some(Duration::from_millis(6500))
    );
    assert_eq!(
        parse_reset_duration("500ms"),
        Some(Duration::from_millis(500))
    );
    assert_eq!(parse_reset_duration("1m2s"), Some(Duration::from_secs(62)));

    // First Groq response returns valid tool call AND reports low remaining tokens (400 < est + 600).
    let srv_groq = MockServer::start(vec![MockResponse::json_with_headers(
        200,
        "OK",
        json!({
            "choices": [{
                "message": {
                    "tool_calls": [{ "function": { "name": "list_windows", "arguments": "{}" } }]
                }
            }]
        }),
        vec![
            ("x-ratelimit-limit-requests", "1000"),
            ("x-ratelimit-remaining-requests", "999"),
            ("x-ratelimit-limit-tokens", "8000"),
            ("x-ratelimit-remaining-tokens", "400"),
            ("x-ratelimit-reset-tokens", "45s"),
            ("x-ratelimit-reset-requests", "1m"),
        ],
    )]);
    // Second turn must pre-emptively skip Groq BEFORE sending (0 extra Groq requests) and go straight to Gemini.
    let srv_gem = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "candidates": [{
                "content": {
                    "parts": [{ "functionCall": { "name": "screenshot", "args": {} } }]
                }
            }]
        }),
    )]);

    let conn = connector_for(&[
        (Provider::Groq, srv_groq.base_url.clone()),
        (Provider::Gemini, srv_gem.base_url.clone()),
    ]);
    let groq = ProviderTarget::new(Provider::Groq, "openai/gpt-oss-120b", ApiKey::new("gsk-1"));
    let gem = ProviderTarget::new(Provider::Gemini, "gemini-4-hydrogen", ApiKey::new("gem-1"));
    let mut planner = MultiProviderPlanner::new(conn.clone(), groq, Some(gem)).expect("planner");

    let screen = sample_screen();
    let turn = Turn {
        goal: "inspect window",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };

    assert_eq!(planner.next_action(&turn).unwrap(), Action::ListWindows);
    assert!(matches!(
        conn.quota_tracker()
            .check_headroom(Provider::Groq, "openai/gpt-oss-120b", 900),
        HeadroomVerdict::SkipQuota(_)
    ));

    assert_eq!(planner.next_action(&turn).unwrap(), Action::Screenshot);
    assert_eq!(srv_groq.take_requests().len(), 1);
    assert_eq!(srv_gem.take_requests().len(), 1);
    assert!(planner
        .last_attempt_summary()
        .unwrap()
        .contains("skipped(quota"));
}

#[test]
fn tool_choice_required_400_fails_over_and_demotes_reliability() {
    let srv_groq = MockServer::start(vec![MockResponse::json(
        400,
        "Bad Request",
        json!({
            "error": {
                "message": "Tool choice is required, but model did not call a tool",
                "type": "invalid_request_error",
                "code": "tool_use_failed"
            }
        }),
    )]);
    let srv_nim = MockServer::start(vec![MockResponse::json(
        200,
        "OK",
        json!({
            "choices": [{
                "message": {
                    "tool_calls": [{ "function": { "name": "list_windows", "arguments": "{}" } }]
                }
            }]
        }),
    )]);

    let conn = connector_for(&[
        (Provider::Groq, srv_groq.base_url.clone()),
        (Provider::NvidiaNim, srv_nim.base_url.clone()),
    ]);
    let groq = ProviderTarget::new(Provider::Groq, "openai/gpt-oss-20b", ApiKey::new("gsk-1"));
    let nim = ProviderTarget::new(Provider::NvidiaNim, "nvidia/nemotron", ApiKey::new("nv-1"));
    let mut planner = MultiProviderPlanner::new(conn.clone(), groq, Some(nim))
        .expect("planner")
        .with_prefer_fastest_text(false);

    let screen = sample_screen();
    let turn = Turn {
        goal: "list windows",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };

    let act = planner
        .next_action(&turn)
        .expect("should fail over cleanly on tool_use_failed 400");
    assert_eq!(act, Action::ListWindows);
    assert!(planner
        .last_attempt_summary()
        .unwrap()
        .contains("malformed_tool"));

    let groq_health = conn
        .quota_tracker()
        .health_of(Provider::Groq, "openai/gpt-oss-20b")
        .expect("reliability recorded");
    assert!(
        groq_health.tool_success_ewma < 0.80,
        "expected demoted reliability score, got {}",
        groq_health.tool_success_ewma
    );
}

#[test]
fn press_keys_rejects_sentences_and_prompts_correction_to_set_text() {
    let err = parse_action("press_keys", json!({ "keys": "Hello from 0VR1D3 M7" }))
        .expect_err("sentence in press_keys must be rejected");
    assert!(matches!(err, ConnectorError::InvalidArgs(ref m) if m.contains("set_text")));

    let long_err = parse_action(
        "press_keys",
        json!({ "keys": "ctrl+shift+alt+super+extremely+long+chord" }),
    )
    .expect_err("overly long press_keys must be rejected");
    assert!(matches!(long_err, ConnectorError::InvalidArgs(_)));

    // Legitimate chords remain valid.
    assert_eq!(
        parse_action("press_keys", json!({ "keys": "ctrl+s" })).unwrap(),
        Action::PressKeys {
            keys: "ctrl+s".into()
        }
    );
    assert_eq!(
        parse_action("press_keys", json!({ "keys": "Esc" })).unwrap(),
        Action::PressKeys { keys: "Esc".into() }
    );

    // End-to-end single-turn retry: model emits sentence in press_keys, connector reminds once,
    // model immediately corrects to set_text.
    let srv_gem = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "functionCall": { "name": "press_keys", "args": { "keys": "Hello from 0VR1D3 M7" } } }]
                    }
                }]
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "functionCall": { "name": "set_text", "args": { "element": 1, "text": "Hello from 0VR1D3 M7" } } }]
                    }
                }]
            }),
        ),
    ]);
    let conn = connector_for(&[(Provider::Gemini, srv_gem.base_url.clone())]);
    let target = ProviderTarget::new(Provider::Gemini, "gemini-4-hydrogen", ApiKey::new("k"));
    let screen = sample_screen();
    let turn = Turn {
        goal: "type Hello from 0VR1D3 M7",
        mode: Mode::Drive,
        outline: &[],
        log: &[],
        screen: &screen,
        image: None,
    };
    let action = rt()
        .block_on(conn.plan_next_action(&target, &turn))
        .expect("should self-correct to set_text");
    assert_eq!(
        action,
        Action::SetText {
            element: 1,
            text: "Hello from 0VR1D3 M7".into()
        }
    );
}

#[test]
fn model_suggester_skips_daily_exhausted_helium_and_routes_dense_and_vision() {
    use crate::quota::{suggest_best_models, targets_from_suggestion, DAILY_EXHAUSTION_SECS};
    use std::time::Duration;

    let srv_gem = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "models": [
                    { "name": "models/gemini-4-helium", "displayName": "Gemini 4 Helium", "supportedGenerationMethods": ["generateContent"] },
                    { "name": "models/gemini-4-hydrogen", "displayName": "Gemini 4 Hydrogen", "supportedGenerationMethods": ["generateContent"] },
                    { "name": "models/gemini-3.5-flash-lite", "displayName": "Gemini 3.5 Flash Lite", "supportedGenerationMethods": ["generateContent"] }
                ]
            }),
        ),
        // Probe for gemini-4-hydrogen
        MockResponse::json(
            200,
            "OK",
            json!({ "candidates": [{ "content": { "parts": [{ "text": "OK" }] } }] }),
        ),
        // Probe for gemini-3.5-flash-lite
        MockResponse::json(
            200,
            "OK",
            json!({ "candidates": [{ "content": { "parts": [{ "text": "OK" }] } }] }),
        ),
    ]);
    let srv_groq = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "data": [
                    { "id": "openai/gpt-oss-120b", "active": true }
                ]
            }),
        ),
        MockResponse::json_with_headers(
            200,
            "OK",
            json!({ "choices": [{ "message": { "content": "OK" } }] }),
            vec![
                ("x-ratelimit-limit-tokens", "8000"),
                ("x-ratelimit-remaining-tokens", "7900"),
            ],
        ),
    ]);
    let srv_nim = MockServer::start(vec![
        MockResponse::json(
            200,
            "OK",
            json!({
                "data": [
                    { "id": "nvidia/llama-3.2-11b-vision-instruct", "active": true }
                ]
            }),
        ),
        MockResponse::json(
            200,
            "OK",
            json!({ "choices": [{ "message": { "content": "OK" } }] }),
        ),
    ]);

    let conn = connector_for(&[
        (Provider::Gemini, srv_gem.base_url.clone()),
        (Provider::Groq, srv_groq.base_url.clone()),
        (Provider::NvidiaNim, srv_nim.base_url.clone()),
    ]);

    // Pre-mark gemini-4-helium as daily exhausted in telemetry cache (simulating restart!).
    conn.quota_tracker().record_daily_exhausted(
        Provider::Gemini,
        "gemini-4-helium",
        Duration::from_secs(DAILY_EXHAUSTION_SECS),
        "requests per day exceeded",
    );

    let configured = vec![
        (Provider::Gemini, ApiKey::new("gem-k")),
        (Provider::Groq, ApiKey::new("groq-k")),
        (Provider::NvidiaNim, ApiKey::new("nim-k")),
    ];
    let suggestion = rt().block_on(suggest_best_models(&conn, &configured, true));

    // Must NEVER pick daily-exhausted gemini-4-helium for primary, backup, OR vision!
    assert_ne!(
        suggestion.primary.as_ref().map(|r| r.model.as_str()),
        Some("gemini-4-helium")
    );
    assert_ne!(
        suggestion.vision_model.as_ref().map(|r| r.model.as_str()),
        Some("gemini-4-helium")
    );
    assert!(suggestion
        .backup_chain
        .iter()
        .all(|b| b.model != "gemini-4-helium"));

    // Vision model must be healthy Gemini multimodal (or NIM VL), never helium.
    let vis = suggestion
        .vision_model
        .as_ref()
        .expect("vision model picked");
    assert!(vis.supports_vision);
    assert!(
        vis.model == "gemini-4-hydrogen"
            || vis.model == "gemini-3.5-flash-lite"
            || vis.model == "nvidia/llama-3.2-11b-vision-instruct"
    );

    // Slot 0 of targets_from_suggestion must NEVER be gemini-4-helium!
    let mut key_map = HashMap::new();
    for (p, k) in configured {
        key_map.insert(p, k);
    }
    let targets = targets_from_suggestion(&suggestion, &key_map);
    assert!(targets.iter().all(|t| t.model != "gemini-4-helium"));
    assert!(targets
        .iter()
        .all(|t| t.vision_model.as_deref() != Some("gemini-4-helium")));

    // Dense prompt (>= 1500 tokens) must score high-TPM Gemini/NIM ahead of 8K-TPM Groq!
    let groq_dense = conn.quota_tracker().score_candidate(
        Provider::Groq,
        "openai/gpt-oss-120b",
        2_000,
        false,
        true,
    );
    let gem_dense = conn.quota_tracker().score_candidate(
        Provider::Gemini,
        "gemini-4-hydrogen",
        2_000,
        false,
        true,
    );
    let nim_dense = conn.quota_tracker().score_candidate(
        Provider::NvidiaNim,
        "nvidia/llama-3.2-11b-vision-instruct",
        2_000,
        false,
        true,
    );
    assert!(
        gem_dense > groq_dense && nim_dense > groq_dense,
        "expected dense turn to prefer Gemini/NIM over 8K-TPM Groq: gem={gem_dense:.3} nim={nim_dense:.3} groq={groq_dense:.3}"
    );
}

#[test]
fn text_turns_rank_fast_models_ahead_of_heavy_vl_and_gpt_oss_20b() {
    let conn = Connector::with_base_urls(&HashMap::new()).unwrap();
    let tracker = conn.quota_tracker();

    // Plain text turn: groq/openai/gpt-oss-120b and gemini-3.1-flash-lite must beat
    // heavy VL models and groq/openai/gpt-oss-20b.
    let gpt120 = tracker.score_candidate(Provider::Groq, "openai/gpt-oss-120b", 800, false, true);
    let gpt20 = tracker.score_candidate(Provider::Groq, "openai/gpt-oss-20b", 800, false, true);
    let gem_lite =
        tracker.score_candidate(Provider::Gemini, "gemini-3.1-flash-lite", 800, false, true);
    let nim_vl = tracker.score_candidate(
        Provider::NvidiaNim,
        "nvidia/nemotron-3.5-super-vl-120b-a12b",
        800,
        false,
        true,
    );
    assert!(
        gpt120 > nim_vl && gem_lite > nim_vl,
        "expected fast text models ahead of heavy VL on text turn: gpt120={gpt120:.3} gem_lite={gem_lite:.3} nim_vl={nim_vl:.3}"
    );
    assert!(
        gpt120 > gpt20 && gem_lite > gpt20,
        "expected gpt-oss-120b and flash-lite ahead of gpt-oss-20b: gpt120={gpt120:.3} gem_lite={gem_lite:.3} gpt20={gpt20:.3}"
    );

    // Dense text turn: gemini-3.1-flash-lite still beats heavy VL and gpt-oss-20b.
    let gem_lite_dense = tracker.score_candidate(
        Provider::Gemini,
        "gemini-3.1-flash-lite",
        2_000,
        false,
        true,
    );
    let nim_vl_dense = tracker.score_candidate(
        Provider::NvidiaNim,
        "nvidia/nemotron-3.5-super-vl-120b-a12b",
        2_000,
        false,
        true,
    );
    assert!(
        gem_lite_dense > nim_vl_dense,
        "expected flash-lite ahead of heavy VL on dense text turn: gem_lite={gem_lite_dense:.3} nim_vl={nim_vl_dense:.3}"
    );

    // Vision turn: nvidia/nemotron-3.5-super-vl-120b-a12b IS prioritized ahead of plain text models.
    let nim_vl_vis = tracker.score_candidate(
        Provider::NvidiaNim,
        "nvidia/nemotron-3.5-super-vl-120b-a12b",
        1_800,
        true,
        false,
    );
    let groq_vis =
        tracker.score_candidate(Provider::Groq, "openai/gpt-oss-120b", 1_800, true, false);
    assert!(
        nim_vl_vis > groq_vis,
        "expected heavy VL prioritized on vision turn: nim_vl={nim_vl_vis:.3} groq={groq_vis:.3}"
    );
}

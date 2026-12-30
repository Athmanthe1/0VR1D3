//! Tauri v2 desktop shell for 0VR1D3.
//!
//! Only `OrbWindow` stays alive at idle; `CommandBarWindow` and `SettingsWindow`
//! are created lazily on demand and destroyed when closed. API keys live strictly
//! in `SecretStore` (Windows Credential Manager on Windows, session memory on Linux)
//! and are never returned to the frontend.

use exec_core::engine::{self, Human, StepMetrics, TaskResult};
use exec_core::policy::Config as PolicyConfig;
use exec_core::types::Mode;
use planner::{ApiKey, Connector, ModelInfo, MultiProviderPlanner, Provider, ProviderTarget};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewUrl,
    WebviewWindowBuilder,
};
use windows_backend::{SecretStore, WindowsBackend};

pub const ORB_WINDOW_LABEL: &str = "OrbWindow";
pub const COMMAND_BAR_LABEL: &str = "CommandBarWindow";
pub const SETTINGS_LABEL: &str = "SettingsWindow";
const STATE_EVENT: &str = "ovr1d3://state";
const TASK_EVENT: &str = "ovr1d3://task";

const COMMAND_BAR_WIDTH: f64 = 580.0;
const COMMAND_BAR_MIN_HEIGHT: f64 = 64.0;
const COMMAND_BAR_MAX_HEIGHT: f64 = 360.0;

/// Non-secret session preferences synchronized across lazy windows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfigSnapshot {
    pub mode: Mode,
    pub active_provider: Provider,
    pub planner_models: HashMap<Provider, String>,
    pub vision_models: HashMap<Provider, String>,
    pub key_status: HashMap<Provider, bool>,
    pub secret_backend: String,
}

struct SessionPrefs {
    mode: Mode,
    active_provider: Provider,
    planner_models: HashMap<Provider, String>,
    vision_models: HashMap<Provider, String>,
}

impl Default for SessionPrefs {
    fn default() -> Self {
        Self {
            mode: Mode::DryRun,
            active_provider: Provider::Gemini,
            planner_models: HashMap::new(),
            vision_models: HashMap::new(),
        }
    }
}

/// Live status event emitted to `CommandBarWindow` during `DryRun` / `Guide` execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskUpdate {
    pub status: String, // "running" | "done" | "stopped" | "failed"
    pub mode: Mode,
    pub previous_step: Option<String>,
    pub active_step: String,
    pub summary: String,
    pub metrics: Option<StepMetrics>,
}

/// Shared Tauri-managed application state.
pub struct AppState {
    secrets: Box<dyn SecretStore>,
    connector: Connector,
    prefs: Mutex<SessionPrefs>,
    task_cancel: Arc<AtomicBool>,
    task_running: Arc<AtomicBool>,
}

impl AppState {
    fn new() -> Result<Self, String> {
        let connector = Connector::new()
            .map_err(|e| format!("failed to initialize HTTP model connector: {e}"))?;
        Ok(Self {
            secrets: windows_backend::default_store(),
            connector,
            prefs: Mutex::new(SessionPrefs::default()),
            task_cancel: Arc::new(AtomicBool::new(false)),
            task_running: Arc::new(AtomicBool::new(false)),
        })
    }

    fn snapshot(&self) -> Result<AppConfigSnapshot, String> {
        let prefs = self
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        let mut key_status = HashMap::new();
        for &provider in Provider::ALL {
            key_status.insert(provider, self.secrets.has(provider.as_str())?);
        }
        Ok(AppConfigSnapshot {
            mode: prefs.mode,
            active_provider: prefs.active_provider,
            planner_models: prefs.planner_models.clone(),
            vision_models: prefs.vision_models.clone(),
            key_status,
            secret_backend: self.secrets.backend_label().to_string(),
        })
    }

    fn read_key(&self, provider: Provider) -> Result<ApiKey, String> {
        match self.secrets.get(provider.as_str())? {
            Some(secret) => Ok(ApiKey::new(secret.as_str())),
            None => Err(format!(
                "No {} API key saved. Open Settings to add one.",
                provider.display_name()
            )),
        }
    }
}

fn emit_state(app: &AppHandle, state: &AppState) {
    if let Ok(snap) = state.snapshot() {
        let _ = app.emit(STATE_EVENT, snap);
    }
}

#[tauri::command]
fn get_app_state(state: State<'_, AppState>) -> Result<AppConfigSnapshot, String> {
    state.snapshot()
}

#[tauri::command]
fn set_active_mode(app: AppHandle, state: State<'_, AppState>, mode: Mode) -> Result<(), String> {
    {
        let mut prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        prefs.mode = mode;
    }
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_active_provider(
    app: AppHandle,
    state: State<'_, AppState>,
    provider: Provider,
) -> Result<(), String> {
    {
        let mut prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        prefs.active_provider = provider;
    }
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_active_models(
    app: AppHandle,
    state: State<'_, AppState>,
    provider: Provider,
    planner_model: Option<String>,
    vision_model: Option<String>,
) -> Result<(), String> {
    {
        let mut prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        match planner_model {
            Some(m) if !m.trim().is_empty() => {
                prefs.planner_models.insert(provider, m.trim().to_string());
            }
            _ => {
                prefs.planner_models.remove(&provider);
            }
        }
        match vision_model {
            Some(m) if !m.trim().is_empty() => {
                prefs.vision_models.insert(provider, m.trim().to_string());
            }
            _ => {
                prefs.vision_models.remove(&provider);
            }
        }
    }
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn save_api_key(
    app: AppHandle,
    state: State<'_, AppState>,
    provider: Provider,
    key: String,
) -> Result<(), String> {
    state.secrets.save(provider.as_str(), &key)?;
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn has_api_key(state: State<'_, AppState>, provider: Provider) -> Result<bool, String> {
    state.secrets.has(provider.as_str())
}

#[tauri::command]
fn delete_api_key(
    app: AppHandle,
    state: State<'_, AppState>,
    provider: Provider,
) -> Result<(), String> {
    state.secrets.delete(provider.as_str())?;
    {
        let mut prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        prefs.planner_models.remove(&provider);
        prefs.vision_models.remove(&provider);
    }
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
async fn test_provider_key(
    state: State<'_, AppState>,
    provider: Provider,
) -> Result<usize, String> {
    let key = state.read_key(provider)?;
    state
        .connector
        .test_key(provider, &key)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_provider_models(
    state: State<'_, AppState>,
    provider: Provider,
) -> Result<Vec<ModelInfo>, String> {
    let key = state.read_key(provider)?;
    state
        .connector
        .list_models(provider, &key)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_typed_chat(
    state: State<'_, AppState>,
    provider: Provider,
    model: String,
    prompt: String,
) -> Result<String, String> {
    let trimmed_prompt = prompt.trim();
    if trimmed_prompt.is_empty() {
        return Err("Enter a message before sending.".into());
    }
    let key = state.read_key(provider)?;
    state
        .connector
        .chat_once(provider, &model, &key, trimmed_prompt)
        .await
        .map_err(|e| e.to_string())
}

fn position_command_bar(app: &AppHandle, win: &tauri::WebviewWindow) {
    if let Ok(Some(monitor)) = app.primary_monitor() {
        let size = monitor.size();
        let pos = monitor.position();
        let scale = monitor.scale_factor();
        let bar_w_px = (COMMAND_BAR_WIDTH * scale) as i32;
        let x = pos.x + ((size.width as i32 - bar_w_px) / 2).max(0);
        let y = pos.y + (size.height as f64 * 0.22) as i32;
        let _ = win.set_position(PhysicalPosition::new(x, y));
    } else {
        let _ = win.center();
    }
}

#[cfg(windows)]
fn exclude_window_from_capture(win: &tauri::WebviewWindow) {
    match win.hwnd() {
        Ok(hwnd) => {
            if let Err(err) = windows_backend::set_window_exclude_from_capture(hwnd.0 as isize) {
                eprintln!(
                    "[0VR1D3] WDA_EXCLUDEFROMCAPTURE failed for {}: {err}",
                    win.label()
                );
            }
        }
        Err(err) => {
            eprintln!("[0VR1D3] hwnd() failed for {}: {err}", win.label());
        }
    }
}

#[cfg(not(windows))]
fn exclude_window_from_capture(_win: &tauri::WebviewWindow) {}

fn focus_existing_window(win: &tauri::WebviewWindow) {
    exclude_window_from_capture(win);
    if let Err(err) = win.unminimize() {
        eprintln!("[0VR1D3] unminimize() failed for {}: {err}", win.label());
    }
    if let Err(err) = win.show() {
        eprintln!("[0VR1D3] show() failed for {}: {err}", win.label());
    }
    if let Err(err) = win.set_focus() {
        eprintln!("[0VR1D3] set_focus() failed for {}: {err}", win.label());
    }
}

struct RunningGuard(Arc<AtomicBool>);
impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct TauriHuman {
    app: AppHandle,
    mode: Mode,
    previous_step: Option<String>,
    active_step: String,
    last_metrics: Option<StepMetrics>,
}

impl TauriHuman {
    fn new(app: AppHandle, mode: Mode) -> Self {
        Self {
            app,
            mode,
            previous_step: None,
            active_step: "Reading active window...".into(),
            last_metrics: None,
        }
    }

    fn emit(&self, status: &str, summary: &str) {
        let _ = self.app.emit(
            TASK_EVENT,
            TaskUpdate {
                status: status.to_string(),
                mode: self.mode,
                previous_step: self.previous_step.clone(),
                active_step: self.active_step.clone(),
                summary: summary.to_string(),
                metrics: self.last_metrics,
            },
        );
    }
}

impl Human for TauriHuman {
    fn approve(&mut self, what: &str, why: &str) -> bool {
        // Step 4 is strictly read-only; physical approval card arrives in Step 5.
        self.previous_step = Some(self.active_step.clone());
        self.active_step = format!("Blocked (needs approval): {what}");
        self.emit("running", why);
        false
    }

    fn ask(&mut self, question: &str) -> Option<String> {
        self.previous_step = Some(self.active_step.clone());
        self.active_step = question.to_string();
        self.emit("running", "User reply required");
        None
    }

    fn notify(&mut self, line: &str) {
        self.previous_step = Some(self.active_step.clone());
        self.active_step = line.to_string();
        self.emit("running", "");
    }

    fn on_step_metrics(&mut self, metrics: StepMetrics) {
        self.last_metrics = Some(metrics);
        self.emit("running", "");
    }
}

#[tauri::command]
fn start_task(
    app: AppHandle,
    state: State<'_, AppState>,
    goal: String,
    mode: Mode,
) -> Result<(), String> {
    let trimmed = goal.trim().to_string();
    if trimmed.is_empty() {
        return Err("Enter a goal before starting.".into());
    }
    if !matches!(mode, Mode::DryRun | Mode::Guide) {
        return Err(
            "Background and Drive modes are disabled until Step 5 (Stop/Approval) and Step 6 pass."
                .into(),
        );
    }

    let (primary_provider, primary_model, backup_target) = {
        let prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        let provider = prefs.active_provider;
        let model = prefs
            .planner_models
            .get(&provider)
            .cloned()
            .unwrap_or_default();
        if model.trim().is_empty() {
            return Err(
                "No planner model selected. Refresh models in Settings and pick one.".into(),
            );
        }
        let backup = Provider::ALL
            .iter()
            .copied()
            .find(|&p| p != provider)
            .and_then(|bp| {
                let bm = prefs.planner_models.get(&bp)?.clone();
                let bk = state.read_key(bp).ok()?;
                Some(ProviderTarget::new(bp, bm, bk))
            });
        (provider, model, backup)
    };

    let primary_key = state.read_key(primary_provider)?;
    let primary_target = ProviderTarget::new(primary_provider, primary_model, primary_key);

    if state
        .task_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("A task is already running. Press Stop first.".into());
    }

    state.task_cancel.store(false, Ordering::SeqCst);
    let cancel = Arc::clone(&state.task_cancel);
    let running = Arc::clone(&state.task_running);
    // Reuse the shared reqwest::Client / TLS connection pool across commands.
    let connector = state.connector.clone();

    let spawn_res = thread::Builder::new()
        .name("ovr1d3-engine".into())
        .spawn(move || {
            let _running_guard = RunningGuard(running);
            let mut human = TauriHuman::new(app.clone(), mode);
            human.emit("running", &format!("Starting {mode:?} task..."));

            let mut planner =
                match MultiProviderPlanner::new(connector, primary_target, backup_target) {
                    Ok(p) => p,
                    Err(e) => {
                        human.active_step = "Planner runtime failed".into();
                        human.emit("failed", &e.to_string());
                        return;
                    }
                };

            let mut backend = WindowsBackend::new();
            let _ = backend.capture_target_window();
            let cfg = PolicyConfig::default();

            let result = engine::run(
                &trimmed,
                mode,
                &mut backend,
                &mut planner,
                &mut human,
                &cfg,
                &cancel,
            );
            backend.hide_overlay();

            match result {
                TaskResult::Done(summary) => {
                    human.emit("done", &summary);
                }
                TaskResult::Stopped(reason) => {
                    human.emit("stopped", &reason);
                }
                TaskResult::Failed(reason) => {
                    human.emit("failed", &reason);
                }
            }
        });

    if let Err(err) = spawn_res {
        state.task_running.store(false, Ordering::SeqCst);
        return Err(format!("failed to start task thread: {err}"));
    }

    Ok(())
}

#[tauri::command]
fn stop_task(state: State<'_, AppState>) {
    state.task_cancel.store(true, Ordering::SeqCst);
}

fn ensure_command_bar(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        focus_existing_window(&win);
        return Ok(());
    }
    let win =
        WebviewWindowBuilder::new(app, COMMAND_BAR_LABEL, WebviewUrl::App("index.html".into()))
            .title("0VR1D3 Command Bar")
            .inner_size(COMMAND_BAR_WIDTH, COMMAND_BAR_MIN_HEIGHT)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .shadow(false)
            .build()
            .map_err(|e| {
                let msg = format!("failed to open command bar: {e}");
                eprintln!("[0VR1D3] {msg}");
                msg
            })?;
    exclude_window_from_capture(&win);
    position_command_bar(app, &win);
    if let Err(err) = win.set_focus() {
        eprintln!("[0VR1D3] set_focus() failed for {COMMAND_BAR_LABEL}: {err}");
    }
    Ok(())
}

fn ensure_settings(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(SETTINGS_LABEL) {
        focus_existing_window(&win);
        return Ok(());
    }
    let win = WebviewWindowBuilder::new(app, SETTINGS_LABEL, WebviewUrl::App("index.html".into()))
        .title("0VR1D3 Settings")
        .inner_size(760.0, 580.0)
        .min_inner_size(640.0, 480.0)
        .resizable(true)
        .decorations(true)
        .center()
        .build()
        .map_err(|e| {
            let msg = format!("failed to open settings: {e}");
            eprintln!("[0VR1D3] {msg}");
            msg
        })?;
    exclude_window_from_capture(&win);
    if let Err(err) = win.set_focus() {
        eprintln!("[0VR1D3] set_focus() failed for {SETTINGS_LABEL}: {err}");
    }
    Ok(())
}

/// Async command avoids Windows WebView2 deadlocks when building a window from an IPC call.
#[tauri::command]
async fn open_command_bar(app: AppHandle) -> Result<(), String> {
    ensure_command_bar(&app)
}

#[tauri::command]
async fn toggle_command_bar(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        win.close().map_err(|e| {
            let msg = format!("failed to close command bar: {e}");
            eprintln!("[0VR1D3] {msg}");
            msg
        })?;
        return Ok(());
    }
    ensure_command_bar(&app)
}

#[tauri::command]
async fn close_command_bar(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        win.close().map_err(|e| {
            let msg = format!("failed to close command bar: {e}");
            eprintln!("[0VR1D3] {msg}");
            msg
        })?;
    }
    Ok(())
}

#[tauri::command]
async fn resize_command_bar(app: AppHandle, height: f64) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        let clamped = height.clamp(COMMAND_BAR_MIN_HEIGHT, COMMAND_BAR_MAX_HEIGHT);
        win.set_size(LogicalSize::new(COMMAND_BAR_WIDTH, clamped))
            .map_err(|e| {
                let msg = format!("failed to resize command bar: {e}");
                eprintln!("[0VR1D3] {msg}");
                msg
            })?;
    }
    Ok(())
}

/// Async command avoids Windows WebView2 deadlocks when building a window from an IPC call.
#[tauri::command]
async fn open_settings(app: AppHandle) -> Result<(), String> {
    ensure_settings(&app)
}

#[tauri::command]
async fn close_settings(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(SETTINGS_LABEL) {
        win.close().map_err(|e| {
            let msg = format!("failed to close settings: {e}");
            eprintln!("[0VR1D3] {msg}");
            msg
        })?;
    }
    Ok(())
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let toggle_item = MenuItemBuilder::with_id("toggle_bar", "Command Bar").build(app)?;
    let settings_item = MenuItemBuilder::with_id("open_settings", "Settings...").build(app)?;
    let quit_item = MenuItemBuilder::with_id("quit", "Quit 0VR1D3").build(app)?;

    let menu = MenuBuilder::new(app)
        .item(&toggle_item)
        .item(&settings_item)
        .separator()
        .item(&quit_item)
        .build()?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("0VR1D3")
        .on_menu_event(|app, event| {
            let handle = app.clone();
            match event.id().as_ref() {
                "toggle_bar" => {
                    tauri::async_runtime::spawn(async move {
                        let res = if let Some(win) = handle.get_webview_window(COMMAND_BAR_LABEL) {
                            win.close().map_err(|e| e.to_string())
                        } else {
                            ensure_command_bar(&handle)
                        };
                        if let Err(err) = res {
                            eprintln!("[0VR1D3] tray toggle_bar failed: {err}");
                        }
                    });
                }
                "open_settings" => {
                    tauri::async_runtime::spawn(async move {
                        if let Err(err) = ensure_settings(&handle) {
                            eprintln!("[0VR1D3] tray open_settings failed: {err}");
                        }
                    });
                }
                "quit" => {
                    app.exit(0);
                }
                _ => {}
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    windows_backend::enable_per_monitor_dpi_aware();
    let app_state = match AppState::new() {
        Ok(state) => state,
        Err(err) => {
            eprintln!("[0VR1D3] fatal initialization error: {err}");
            return;
        }
    };
    let builder_res = tauri::Builder::default()
        .manage(app_state)
        .setup(|app| {
            if let Some(orb) = app.get_webview_window(ORB_WINDOW_LABEL) {
                exclude_window_from_capture(&orb);
            }
            // Best-effort tray setup so headless/minimal Linux sessions still open OrbWindow.
            if let Err(err) = setup_tray(app.handle()) {
                eprintln!("[0VR1D3] tray setup skipped: {err}");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_state,
            set_active_mode,
            set_active_provider,
            set_active_models,
            save_api_key,
            has_api_key,
            delete_api_key,
            test_provider_key,
            list_provider_models,
            send_typed_chat,
            start_task,
            stop_task,
            open_command_bar,
            toggle_command_bar,
            close_command_bar,
            resize_command_bar,
            open_settings,
            close_settings,
        ])
        .run(tauri::generate_context!());
    if let Err(err) = builder_res {
        eprintln!("[0VR1D3] error while running 0VR1D3: {err}");
    }
}

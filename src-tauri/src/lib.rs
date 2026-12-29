//! Tauri v2 desktop shell for 0VR1D3.
//!
//! Only `OrbWindow` stays alive at idle; `CommandBarWindow` and `SettingsWindow`
//! are created lazily on demand and destroyed when closed. API keys live strictly
//! in `SecretStore` (Windows Credential Manager on Windows, session memory on Linux)
//! and are never returned to the frontend.

use exec_core::types::Mode;
use planner::{ApiKey, Connector, ModelInfo, Provider};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewUrl,
    WebviewWindowBuilder,
};
use windows_backend::SecretStore;

pub const ORB_WINDOW_LABEL: &str = "OrbWindow";
pub const COMMAND_BAR_LABEL: &str = "CommandBarWindow";
pub const SETTINGS_LABEL: &str = "SettingsWindow";
const STATE_EVENT: &str = "ovr1d3://state";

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

/// Shared Tauri-managed application state.
pub struct AppState {
    secrets: Box<dyn SecretStore>,
    connector: Connector,
    prefs: Mutex<SessionPrefs>,
}

impl AppState {
    fn new() -> Self {
        let connector = Connector::new().expect("failed to initialize HTTP model connector");
        Self {
            secrets: windows_backend::default_store(),
            connector,
            prefs: Mutex::new(SessionPrefs::default()),
        }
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

#[tauri::command]
fn open_command_bar(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        let _ = win.show();
        let _ = win.set_focus();
        return Ok(());
    }
    let win = WebviewWindowBuilder::new(
        &app,
        COMMAND_BAR_LABEL,
        WebviewUrl::App("index.html".into()),
    )
    .title("0VR1D3 Command Bar")
    .inner_size(COMMAND_BAR_WIDTH, COMMAND_BAR_MIN_HEIGHT)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .build()
    .map_err(|e| format!("failed to open command bar: {e}"))?;
    position_command_bar(&app, &win);
    let _ = win.set_focus();
    Ok(())
}

#[tauri::command]
fn toggle_command_bar(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        let _ = win.close();
        return Ok(());
    }
    open_command_bar(app)
}

#[tauri::command]
fn close_command_bar(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        win.close()
            .map_err(|e| format!("failed to close command bar: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn resize_command_bar(app: AppHandle, height: f64) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        let clamped = height.clamp(COMMAND_BAR_MIN_HEIGHT, COMMAND_BAR_MAX_HEIGHT);
        win.set_size(LogicalSize::new(COMMAND_BAR_WIDTH, clamped))
            .map_err(|e| format!("failed to resize command bar: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn open_settings(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(SETTINGS_LABEL) {
        let _ = win.show();
        let _ = win.set_focus();
        return Ok(());
    }
    let win = WebviewWindowBuilder::new(&app, SETTINGS_LABEL, WebviewUrl::App("index.html".into()))
        .title("0VR1D3 Settings")
        .inner_size(760.0, 580.0)
        .min_inner_size(640.0, 480.0)
        .resizable(true)
        .decorations(true)
        .center()
        .build()
        .map_err(|e| format!("failed to open settings: {e}"))?;
    let _ = win.set_focus();
    Ok(())
}

#[tauri::command]
fn close_settings(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(SETTINGS_LABEL) {
        win.close()
            .map_err(|e| format!("failed to close settings: {e}"))?;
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
        .on_menu_event(|app, event| match event.id().as_ref() {
            "toggle_bar" => {
                let _ = toggle_command_bar(app.clone());
            }
            "open_settings" => {
                let _ = open_settings(app.clone());
            }
            "quit" => {
                app.exit(0);
            }
            _ => {}
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(AppState::new())
        .setup(|app| {
            // Best-effort tray setup so headless/minimal Linux sessions still open OrbWindow.
            let _ = setup_tray(app.handle());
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
            open_command_bar,
            toggle_command_bar,
            close_command_bar,
            resize_command_bar,
            open_settings,
            close_settings,
        ])
        .run(tauri::generate_context!())
        .expect("error while running 0VR1D3");
}

//! Tauri v2 desktop shell for 0VR1D3.
//!
//! Only `OrbWindow` stays alive at idle; `CommandBarWindow` and `SettingsWindow`
//! are created lazily on demand and destroyed when closed. API keys live strictly
//! in `SecretStore` (Windows Credential Manager on Windows, session memory on Linux)
//! and are never returned to the frontend.

mod ask_channel;
mod history;

use ask_channel::{AskManager, AskPayload, ASK_TIMEOUT_SECS};
use exec_core::engine::{self, Backend, Human, StepMetrics, TaskResult};
use exec_core::policy::Config as PolicyConfig;
use exec_core::types::{Action, Mode, Outcome, Snapshot};
use history::{now_epoch_ms, HistoryEntry, HistoryStore};
use planner::{
    suggest_best_models as run_suggest_best_models, ApiKey, Connector, ModelInfo, ModelSuggestion,
    MultiProviderPlanner, Provider, ProviderTarget,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewUrl,
    WebviewWindowBuilder,
};
use windows_backend::{
    global_safety, monotonic_ms, InputHookHandle, PhysicalClickVerdict, SecretStore,
    WindowsBackend, APPROVAL_TIMEOUT_SECS, PHYSICAL_CLICK_WINDOW_MS,
};

pub const ORB_WINDOW_LABEL: &str = "OrbWindow";
pub const COMMAND_BAR_LABEL: &str = "CommandBarWindow";
pub const SETTINGS_LABEL: &str = "SettingsWindow";
pub const APPROVAL_CARD_LABEL: &str = "ApprovalCardWindow";
const STATE_EVENT: &str = "ovr1d3://state";
const TASK_EVENT: &str = "ovr1d3://task";
const ASK_EVENT: &str = "ovr1d3://ask";
const APPROVAL_WARNING_EVENT: &str = "ovr1d3://approval-warning";

const COMMAND_BAR_WIDTH: f64 = 580.0;
const COMMAND_BAR_MIN_HEIGHT: f64 = 64.0;
const COMMAND_BAR_MAX_HEIGHT: f64 = 360.0;
const APPROVAL_CARD_WIDTH: f64 = 420.0;
const APPROVAL_CARD_HEIGHT: f64 = 276.0;

/// Non-secret session preferences synchronized across lazy windows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfigSnapshot {
    pub mode: Mode,
    pub active_provider: Provider,
    pub planner_models: HashMap<Provider, String>,
    pub vision_models: HashMap<Provider, String>,
    pub prefer_fastest_text: bool,
    pub smart_auto: bool,
    pub key_status: HashMap<Provider, bool>,
    pub secret_backend: String,
}

struct SessionPrefs {
    mode: Mode,
    active_provider: Provider,
    planner_models: HashMap<Provider, String>,
    vision_models: HashMap<Provider, String>,
    live_models: HashMap<Provider, Vec<ModelInfo>>,
    prefer_fastest_text: bool,
    smart_auto: bool,
}

impl Default for SessionPrefs {
    fn default() -> Self {
        Self {
            mode: Mode::DryRun,
            active_provider: Provider::Gemini,
            planner_models: HashMap::new(),
            vision_models: HashMap::new(),
            live_models: HashMap::new(),
            prefer_fastest_text: true,
            smart_auto: true,
        }
    }
}

/// Live status event emitted to `OrbWindow` and `CommandBarWindow` during task execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskUpdate {
    /// One of: "idle" | "thinking" | "waiting_approval" | "paused" | "done" | "stopped" | "failed"
    pub status: String,
    pub mode: Mode,
    pub previous_step: Option<String>,
    pub active_step: String,
    pub summary: String,
    pub metrics: Option<StepMetrics>,
    pub paused: bool,
}

/// Non-secret payload shown in the lazy `ApprovalCardWindow`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalPayload {
    pub token: u64,
    pub action: String,
    pub target: String,
    pub reason: String,
    pub timeout_secs: u64,
}

/// Logical CSS rect of the Approve button reported by `ApprovalCardWindow`.
#[derive(Debug, Clone, Deserialize)]
pub struct ButtonRectDto {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub device_pixel_ratio: f64,
}

struct PendingApproval {
    payload: ApprovalPayload,
    tx: mpsc::SyncSender<bool>,
}

/// Shared Tauri-managed application state.
pub struct AppState {
    secrets: Box<dyn SecretStore>,
    connector: Connector,
    prefs: Mutex<SessionPrefs>,
    task_running: Arc<AtomicBool>,
    last_external_hwnd: AtomicIsize,
    asks: Arc<AskManager>,
    history: Arc<HistoryStore>,
    pending_approval: Arc<Mutex<Option<PendingApproval>>>,
    next_approval_token: Arc<AtomicU64>,
    _input_hooks: Option<InputHookHandle>,
}

impl AppState {
    fn new() -> Result<Self, String> {
        let connector = Connector::new()
            .map_err(|e| format!("failed to initialize HTTP model connector: {e}"))?;
        let input_hooks = match windows_backend::start_input_hooks() {
            Ok(h) => Some(h),
            Err(err) => {
                eprintln!("[0VR1D3] warning: input hooks unavailable: {err}");
                None
            }
        };
        Ok(Self {
            secrets: windows_backend::default_store(),
            connector,
            prefs: Mutex::new(SessionPrefs::default()),
            task_running: Arc::new(AtomicBool::new(false)),
            last_external_hwnd: AtomicIsize::new(0),
            asks: Arc::new(AskManager::new()),
            history: Arc::new(HistoryStore::default_store()),
            pending_approval: Arc::new(Mutex::new(None)),
            next_approval_token: Arc::new(AtomicU64::new(1)),
            _input_hooks: input_hooks,
        })
    }

    /// Record the currently focused non-0VR1D3 window before showing our own windows.
    /// Never overwrites a previously saved external handle with 0VR1D3 itself.
    fn capture_external_hwnd(&self) {
        if let Some(hwnd) = windows_backend::capture_foreground_external_hwnd() {
            self.last_external_hwnd.store(hwnd, Ordering::SeqCst);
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
            prefer_fastest_text: prefs.prefer_fastest_text,
            smart_auto: prefs.smart_auto,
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
fn set_prefer_fastest_text(
    app: AppHandle,
    state: State<'_, AppState>,
    prefer: bool,
) -> Result<(), String> {
    {
        let mut prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        prefs.prefer_fastest_text = prefer;
    }
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
fn set_smart_auto(app: AppHandle, state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    {
        let mut prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        prefs.smart_auto = enabled;
    }
    emit_state(&app, &state);
    Ok(())
}

#[tauri::command]
async fn suggest_best_models(state: State<'_, AppState>) -> Result<ModelSuggestion, String> {
    let mut configured = Vec::new();
    for &provider in Provider::ALL {
        if let Ok(Some(secret)) = state.secrets.get(provider.as_str()) {
            let key = ApiKey::new(secret.as_str());
            if !key.is_empty() {
                configured.push((provider, key));
            }
        }
    }
    if configured.is_empty() {
        return Err("Save at least one API key (Gemini, Groq, or NVIDIA NIM) first.".into());
    }
    let prefer_fast = state
        .prefs
        .lock()
        .map(|p| p.prefer_fastest_text)
        .unwrap_or(true);
    let suggestion = run_suggest_best_models(&state.connector, &configured, prefer_fast).await;
    if let Ok(mut prefs) = state.prefs.lock() {
        for (p, catalog) in &suggestion.healthy_catalog {
            prefs.live_models.insert(*p, catalog.clone());
        }
    }
    Ok(suggestion)
}

#[tauri::command]
fn apply_model_suggestion(
    app: AppHandle,
    state: State<'_, AppState>,
    suggestion: ModelSuggestion,
) -> Result<(), String> {
    {
        let mut prefs = state
            .prefs
            .lock()
            .map_err(|_| "application state lock poisoned".to_string())?;
        for (p, catalog) in &suggestion.healthy_catalog {
            prefs.live_models.insert(*p, catalog.clone());
        }
        if let Some(ref primary) = suggestion.primary {
            prefs.active_provider = primary.provider;
            prefs
                .planner_models
                .insert(primary.provider, primary.model.clone());
        }
        for b in &suggestion.backup_chain {
            prefs
                .planner_models
                .entry(b.provider)
                .or_insert_with(|| b.model.clone());
        }
        if let Some(ref vis) = suggestion.vision_model {
            prefs.vision_models.insert(vis.provider, vis.model.clone());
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
        prefs.live_models.remove(&provider);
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
    let models = state
        .connector
        .list_models(provider, &key)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(mut prefs) = state.prefs.lock() {
        prefs.live_models.insert(provider, models.clone());
    }
    Ok(models)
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
        global_safety().finish_task();
        self.0.store(false, Ordering::SeqCst);
    }
}

fn infer_target_from_action(what: &str) -> String {
    if let Some((_, app)) = what.rsplit_once(" in ") {
        let trimmed = app.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "Active target window".to_string()
}

fn position_approval_card(app: &AppHandle, win: &tauri::WebviewWindow) {
    if let Ok(Some(monitor)) = app.primary_monitor() {
        let size = monitor.size();
        let pos = monitor.position();
        let scale = monitor.scale_factor();
        let w_px = (APPROVAL_CARD_WIDTH * scale) as i32;
        let h_px = (APPROVAL_CARD_HEIGHT * scale) as i32;
        let x = pos.x + ((size.width as i32 - w_px) / 2).max(0);
        let y = pos.y + ((size.height as i32 - h_px) / 3).max(0);
        let _ = win.set_position(PhysicalPosition::new(x, y));
    } else {
        let _ = win.center();
    }
}

fn ensure_approval_card(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(APPROVAL_CARD_LABEL) {
        focus_existing_window(&win);
        return Ok(());
    }
    let win = WebviewWindowBuilder::new(
        app,
        APPROVAL_CARD_LABEL,
        WebviewUrl::App("index.html".into()),
    )
    .title("0VR1D3 Approval Required")
    .inner_size(APPROVAL_CARD_WIDTH, APPROVAL_CARD_HEIGHT)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .build()
    .map_err(|e| {
        let msg = format!("failed to open approval card: {e}");
        eprintln!("[0VR1D3] {msg}");
        msg
    })?;
    exclude_window_from_capture(&win);
    position_approval_card(app, &win);
    if let Err(err) = win.set_focus() {
        eprintln!("[0VR1D3] set_focus() failed for {APPROVAL_CARD_LABEL}: {err}");
    }
    Ok(())
}

fn close_approval_card_async(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(win) = handle.get_webview_window(APPROVAL_CARD_LABEL) {
            if let Err(err) = win.close() {
                eprintln!("[0VR1D3] close() failed for {APPROVAL_CARD_LABEL}: {err}");
            }
        }
    });
}

/// Compute the physical screen bounds of the Approve button inside `ApprovalCardWindow`,
/// clamping strictly to the window's real `GetWindowRect` so a hostile frontend cannot
/// expand the accepted hit area beyond the button or window.
#[cfg(windows)]
fn compute_approve_button_screen_rect(
    win: &tauri::WebviewWindow,
    button_rect: Option<&ButtonRectDto>,
) -> Result<exec_core::types::Rect, String> {
    let hwnd = win
        .hwnd()
        .map_err(|e| format!("cannot read approval window HWND: {e}"))?;
    let win_rect = windows_backend::get_window_rect(hwnd.0 as isize)?;
    if win_rect.w <= 0 || win_rect.h <= 0 {
        return Err("approval window has empty bounds".into());
    }
    let Some(btn) = button_rect else {
        return Err("missing Approve button bounds".into());
    };
    let dpr = if btn.device_pixel_ratio.is_finite() && btn.device_pixel_ratio > 0.0 {
        btn.device_pixel_ratio.clamp(0.5, 4.0)
    } else {
        1.0
    };
    if !btn.x.is_finite() || !btn.y.is_finite() || !btn.w.is_finite() || !btn.h.is_finite() {
        return Err("invalid Approve button coordinates".into());
    }
    let bx = (btn.x * dpr).round() as i32;
    let by = (btn.y * dpr).round() as i32;
    let bw = (btn.w * dpr).round() as i32;
    let bh = (btn.h * dpr).round() as i32;
    if bw <= 0 || bh <= 0 || bx < 0 || by < 0 {
        return Err("Approve button bounds are out of range".into());
    }
    if bx.saturating_add(bw) > win_rect.w.saturating_add(2)
        || by.saturating_add(bh) > win_rect.h.saturating_add(2)
    {
        return Err("Approve button bounds exceed approval window".into());
    }
    Ok(exec_core::types::Rect {
        x: win_rect.x.saturating_add(bx),
        y: win_rect.y.saturating_add(by),
        w: bw,
        h: bh,
    })
}

fn hide_command_bar(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        if let Err(err) = win.hide() {
            eprintln!("[0VR1D3] hide() failed for {COMMAND_BAR_LABEL}: {err}");
        }
    }
}

fn show_command_bar_for_ask(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = ensure_command_bar(&handle) {
            eprintln!("[0VR1D3] failed to show CommandBarWindow for ask_user: {err}");
        }
    });
}

/// Thin wrapper keeping `active_target_hwnd` synchronized with `WindowsBackend` so
/// post-approval / post-ask / post-resume handoff always restores foreground to the
/// CURRENT locked target window (even after `open_app` / `focus_window`).
struct TrackingBackend {
    inner: WindowsBackend,
    active_target_hwnd: Arc<AtomicIsize>,
}

impl TrackingBackend {
    fn sync(&self) {
        if let Some(hwnd) = self.inner.target_hwnd() {
            self.active_target_hwnd.store(hwnd, Ordering::SeqCst);
        }
    }
}

impl Backend for TrackingBackend {
    fn observe(&mut self) -> Result<Snapshot, String> {
        let res = self.inner.observe();
        self.sync();
        res
    }

    fn perform(&mut self, a: &Action, s: &Snapshot, mode: Mode, cancel: &AtomicBool) -> Outcome {
        let res = self.inner.perform(a, s, mode, cancel);
        self.sync();
        res
    }
}

fn restore_target_focus_after_ui(target_hwnd: isize) {
    if target_hwnd != 0 {
        if let Err(err) = windows_backend::force_foreground(target_hwnd) {
            eprintln!("[0VR1D3] handoff force_foreground warning: {err}");
        }
        thread::sleep(Duration::from_millis(40));
    }
}

struct TauriHuman {
    app: AppHandle,
    mode: Mode,
    previous_step: Option<String>,
    active_step: String,
    last_metrics: Option<StepMetrics>,
    steps: usize,
    last_attempt_summary: Option<String>,
    active_target_hwnd: Arc<AtomicIsize>,
    asks: Arc<AskManager>,
    pending_approval: Arc<Mutex<Option<PendingApproval>>>,
    next_approval_token: Arc<AtomicU64>,
}

impl TauriHuman {
    fn new(
        app: AppHandle,
        mode: Mode,
        active_target_hwnd: Arc<AtomicIsize>,
        asks: Arc<AskManager>,
        pending_approval: Arc<Mutex<Option<PendingApproval>>>,
        next_approval_token: Arc<AtomicU64>,
    ) -> Self {
        Self {
            app,
            mode,
            previous_step: None,
            active_step: "Reading active window...".into(),
            last_metrics: None,
            steps: 0,
            last_attempt_summary: None,
            active_target_hwnd,
            asks,
            pending_approval,
            next_approval_token,
        }
    }

    fn emit(&self, status: &str, summary: &str, paused: bool) {
        let _ = self.app.emit(
            TASK_EVENT,
            TaskUpdate {
                status: status.to_string(),
                mode: self.mode,
                previous_step: self.previous_step.clone(),
                active_step: self.active_step.clone(),
                summary: summary.to_string(),
                metrics: self.last_metrics.clone(),
                paused,
            },
        );
    }
}

impl Human for TauriHuman {
    fn approve(&mut self, what: &str, why: &str) -> bool {
        let token = self.next_approval_token.fetch_add(1, Ordering::Relaxed);
        let payload = ApprovalPayload {
            token,
            action: what.to_string(),
            target: infer_target_from_action(what),
            reason: why.to_string(),
            timeout_secs: APPROVAL_TIMEOUT_SECS,
        };
        let (tx, rx) = mpsc::sync_channel::<bool>(1);

        {
            let Ok(mut slot) = self.pending_approval.lock() else {
                return false;
            };
            *slot = Some(PendingApproval { payload, tx });
        }

        // Disarm Drive BEFORE showing 0VR1D3's own modal so physical mouse moves/clicks
        // on Approve Action NEVER trip WH_MOUSE_LL -> paused = true.
        // The physical mouse hook remains active to verify real hardware clicks.
        let was_drive_active = global_safety().is_drive_active();
        global_safety().set_drive_active(false);
        global_safety().set_approval_active(true);

        self.previous_step = Some(self.active_step.clone());
        self.active_step = format!("Approval needed: {what}");
        self.emit("waiting_approval", why, false);

        // Spawn lazy ApprovalCardWindow asynchronously so WebView2 never deadlocks.
        let handle = self.app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = ensure_approval_card(&handle) {
                eprintln!("[0VR1D3] {err}");
            }
        });

        let deadline = Instant::now() + Duration::from_secs(APPROVAL_TIMEOUT_SECS);
        let mut decision = false;
        while Instant::now() < deadline {
            if global_safety().is_cancelled() || global_safety().take_approval_esc_declined() {
                decision = false;
                break;
            }
            match rx.try_recv() {
                Ok(val) => {
                    decision = val;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    decision = false;
                    break;
                }
            }
        }

        global_safety().set_approval_active(false);
        if let Ok(mut slot) = self.pending_approval.lock() {
            if slot.as_ref().map(|p| p.payload.token) == Some(token) {
                *slot = None;
            }
        }
        close_approval_card_async(&self.app);

        if decision && !global_safety().is_cancelled() {
            // Clean post-approval handoff:
            // 1. Wait up to 500 ms for physical LMB / modifiers to release.
            windows_backend::wait_release_for_handoff();
            // 2. Restore foreground focus to locked target_hwnd before post-approval observe().
            let target = self.active_target_hwnd.load(Ordering::SeqCst);
            if matches!(self.mode, Mode::Drive | Mode::Guide) {
                restore_target_focus_after_ui(target);
            }
            // 3. Re-anchor cursor, clear paused, start 400 ms grace, and THEN re-arm Drive.
            global_safety().resume_for_handoff(was_drive_active);
            self.emit("thinking", "Approved — executing action", false);
        }
        decision
    }

    fn ask(&mut self, question: &str) -> Option<String> {
        let timeout = Duration::from_secs(ASK_TIMEOUT_SECS);
        let (payload, rx) = match self.asks.begin(question, timeout) {
            Ok(pair) => pair,
            Err(err) => {
                eprintln!("[0VR1D3] ask_user setup failed: {err}");
                return None;
            }
        };
        let token = payload.token;

        // Disarm Drive while CommandBarWindow ask prompt is open so typing/clicking our UI never pauses.
        let was_drive_active = global_safety().is_drive_active();
        global_safety().set_drive_active(false);

        self.previous_step = Some(self.active_step.clone());
        self.active_step = question.to_string();
        self.emit("waiting_approval", "Waiting for your reply", false);
        let _ = self.app.emit(ASK_EVENT, Some(payload));
        show_command_bar_for_ask(&self.app);

        let reply = self
            .asks
            .wait_for_answer(token, rx, global_safety().cancel_flag(), timeout);

        let _ = self.app.emit(ASK_EVENT, Option::<AskPayload>::None);
        if reply.is_some() && !global_safety().is_cancelled() {
            hide_command_bar(&self.app);
            windows_backend::wait_release_for_handoff();
            let target = self.active_target_hwnd.load(Ordering::SeqCst);
            if matches!(self.mode, Mode::Drive | Mode::Guide) {
                restore_target_focus_after_ui(target);
            }
            global_safety().resume_for_handoff(was_drive_active);
            self.emit("thinking", "Reply received — continuing", false);
        }
        reply
    }

    fn notify(&mut self, line: &str) {
        self.previous_step = Some(self.active_step.clone());
        self.active_step = line.to_string();
        self.emit("thinking", "", false);
    }

    fn wait_while_paused(&mut self) {
        if !global_safety().is_paused() {
            return;
        }
        let reason = global_safety().pause_reason_string();
        eprintln!("[0VR1D3] [PAUSED] {reason}");
        global_safety().set_drive_active(false);
        self.emit(
            "paused",
            &format!("Paused — physical input detected ({reason})"),
            true,
        );
        while global_safety().is_paused() && !global_safety().is_cancelled() {
            thread::sleep(Duration::from_millis(50));
        }
        if !global_safety().is_cancelled() {
            // Clean post-resume handoff: wait for mouse/key release, restore focus, re-anchor,
            // start 400 ms grace, and ONLY THEN re-arm Drive.
            windows_backend::wait_release_for_handoff();
            let target = self.active_target_hwnd.load(Ordering::SeqCst);
            if self.mode == Mode::Drive {
                restore_target_focus_after_ui(target);
            }
            global_safety().resume_for_handoff(self.mode == Mode::Drive);
            self.emit("thinking", "Resumed", false);
        }
    }

    fn on_step_metrics(&mut self, metrics: StepMetrics) {
        self.steps = metrics.step;
        if let Some(ref attempt) = metrics.attempt_summary {
            self.last_attempt_summary = Some(attempt.clone());
        }
        self.last_metrics = Some(metrics);
        self.emit("thinking", "", false);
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
    // Step 7 keeps all four modes wired through exec-core safety gates and real multi-provider planning.

    let (
        primary_provider,
        primary_model,
        primary_vision,
        primary_fallbacks,
        prefer_fastest_text,
        backup_info,
    ) = {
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
        let vision = prefs.vision_models.get(&provider).cloned();
        let fallbacks = prefs
            .live_models
            .get(&provider)
            .cloned()
            .unwrap_or_default();
        let prefer_fast = prefs.prefer_fastest_text;
        let backups: Vec<ProviderTarget> = Provider::ALL
            .iter()
            .copied()
            .filter(|&p| p != provider)
            .filter_map(|bp| {
                let bm = prefs.planner_models.get(&bp)?.clone();
                let bv = prefs.vision_models.get(&bp).cloned();
                let bf = prefs.live_models.get(&bp).cloned().unwrap_or_default();
                let bk = state.read_key(bp).ok()?;
                Some(
                    ProviderTarget::new(bp, bm, bk)
                        .with_vision_model(bv)
                        .with_fallback_models(bf),
                )
            })
            .collect();
        (provider, model, vision, fallbacks, prefer_fast, backups)
    };

    let primary_key = state.read_key(primary_provider)?;
    let primary_label = format!("{}/{}", primary_provider.as_str(), primary_model);
    let primary_target = ProviderTarget::new(primary_provider, primary_model, primary_key)
        .with_vision_model(primary_vision)
        .with_fallback_models(primary_fallbacks);

    let mut backup_targets = backup_info;
    let backup_target = if backup_targets.is_empty() {
        None
    } else {
        Some(backup_targets.remove(0))
    };
    let extra_backups = backup_targets;

    // Read raw secret values strictly to scrub accidental echoes before writing history.jsonl.
    let mut secret_scrub_bufs = Vec::new();
    for &provider in Provider::ALL {
        if let Ok(Some(sec)) = state.secrets.get(provider.as_str()) {
            secret_scrub_bufs.push(sec);
        }
    }

    if state
        .task_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("A task is already running. Press Stop first.".into());
    }

    // Grab the pre-CommandBar external HWND before hiding CommandBarWindow.
    let saved_external_hwnd = state.last_external_hwnd.load(Ordering::SeqCst);

    // Hide CommandBarWindow before acting modes start so it never causes "covered" hit-tests.
    // Keep it visible for DryRun so the user immediately reads the dry-run answer.
    if mode != Mode::DryRun {
        hide_command_bar(&app);
    }

    // Clear cancel and arm task state inside the engine thread after any start Enter/modifier
    // keys are released so launching a Drive run never immediately pauses on trailing key-up.
    let running = Arc::clone(&state.task_running);
    let asks = Arc::clone(&state.asks);
    let history = Arc::clone(&state.history);
    let pending_approval = Arc::clone(&state.pending_approval);
    let next_approval_token = Arc::clone(&state.next_approval_token);
    // Reuse the shared reqwest::Client / TLS connection pool across commands.
    let connector = state.connector.clone();

    let spawn_res = thread::Builder::new()
        .name("ovr1d3-engine".into())
        .spawn(move || {
            let _running_guard = RunningGuard(running);
            let task_start = Instant::now();
            if mode == Mode::Drive {
                windows_backend::wait_until_start_keys_released();
            }
            if mode != Mode::DryRun {
                thread::sleep(Duration::from_millis(80));
            }
            let active_target_hwnd = Arc::new(AtomicIsize::new(saved_external_hwnd));
            global_safety().start_new_task(mode == Mode::Drive);
            let mut human = TauriHuman::new(
                app.clone(),
                mode,
                Arc::clone(&active_target_hwnd),
                Arc::clone(&asks),
                pending_approval,
                next_approval_token,
            );
            human.emit("thinking", &format!("Starting {mode:?} task..."), false);

            let mut planner =
                match MultiProviderPlanner::new(connector, primary_target, backup_target) {
                    Ok(p) => p
                        .with_extra_backups(extra_backups)
                        .with_prefer_fastest_text(prefer_fastest_text)
                        .with_cancel_check(Arc::new(|| global_safety().is_cancelled())),
                    Err(e) => {
                        let reason = e.to_string();
                        human.active_step = "Planner runtime failed".into();
                        human.emit("failed", &reason, false);
                        let cfg = PolicyConfig::default();
                        let secret_refs: Vec<&str> =
                            secret_scrub_bufs.iter().map(|z| z.as_str()).collect();
                        let _ = history.append_sanitized(
                            &HistoryEntry {
                                timestamp_ms: now_epoch_ms(),
                                goal: trimmed,
                                mode,
                                status: "failed".into(),
                                summary: reason,
                                steps: 0,
                                total_ms: task_start.elapsed().as_millis() as u64,
                                provider_model: Some(primary_label),
                            },
                            &secret_refs,
                            &cfg,
                        );
                        return;
                    }
                };

            let mut inner_backend = WindowsBackend::new();
            if saved_external_hwnd != 0 {
                inner_backend.set_target_hwnd(saved_external_hwnd);
                // Restore foreground to the external target in Drive/Guide only.
                // NEVER steal focus in Background mode.
                if matches!(mode, Mode::Drive | Mode::Guide) {
                    let _ = windows_backend::focus_window_hwnd(saved_external_hwnd);
                    thread::sleep(Duration::from_millis(60));
                }
            } else {
                let _ = inner_backend.capture_target_window();
            }
            if let Some(hwnd) = inner_backend.target_hwnd() {
                active_target_hwnd.store(hwnd, Ordering::SeqCst);
            }
            let mut backend = TrackingBackend {
                inner: inner_backend,
                active_target_hwnd,
            };
            let cfg = PolicyConfig::default();

            let result = engine::run(
                &trimmed,
                mode,
                &mut backend,
                &mut planner,
                &mut human,
                &cfg,
                global_safety().cancel_flag(),
            );
            backend.inner.hide_overlay();
            asks.cancel_active();
            let _ = app.emit(ASK_EVENT, Option::<AskPayload>::None);

            let (status, summary) = match result {
                TaskResult::Done(s) => ("done", s),
                TaskResult::Stopped(r) => ("stopped", r),
                TaskResult::Failed(r) => ("failed", r),
            };
            human.emit(status, &summary, false);

            let secret_refs: Vec<&str> = secret_scrub_bufs.iter().map(|z| z.as_str()).collect();
            let entry = HistoryEntry {
                timestamp_ms: now_epoch_ms(),
                goal: trimmed,
                mode,
                status: status.to_string(),
                summary,
                steps: human.steps,
                total_ms: task_start.elapsed().as_millis() as u64,
                provider_model: human.last_attempt_summary.clone().or(Some(primary_label)),
            };
            if let Err(err) = history.append_sanitized(&entry, &secret_refs, &cfg) {
                eprintln!("[0VR1D3] warning: failed to save task history: {err}");
            }
        });

    if let Err(err) = spawn_res {
        global_safety().finish_task();
        state.task_running.store(false, Ordering::SeqCst);
        return Err(format!("failed to start task thread: {err}"));
    }

    Ok(())
}

#[tauri::command]
fn stop_task(app: AppHandle, state: State<'_, AppState>) {
    global_safety().request_cancel(monotonic_ms());
    state.asks.cancel_active();
    let mode = state.prefs.lock().map(|p| p.mode).unwrap_or(Mode::DryRun);
    let _ = app.emit(ASK_EVENT, Option::<AskPayload>::None);
    let _ = app.emit(
        TASK_EVENT,
        TaskUpdate {
            status: "stopped".into(),
            mode,
            previous_step: None,
            active_step: "stopped by user".into(),
            summary: "stopped by user".into(),
            metrics: None,
            paused: false,
        },
    );
}

#[tauri::command]
fn resume_task() {
    global_safety().resume();
}

#[tauri::command]
fn get_pending_ask(state: State<'_, AppState>) -> Result<Option<AskPayload>, String> {
    state.asks.pending()
}

#[tauri::command]
fn submit_ask_reply(
    state: State<'_, AppState>,
    token: u64,
    reply: Option<String>,
) -> Result<(), String> {
    state.asks.respond(token, reply)
}

#[tauri::command]
fn get_task_history(state: State<'_, AppState>) -> Result<Vec<HistoryEntry>, String> {
    state.history.load_recent(Some(50))
}

#[tauri::command]
fn clear_task_history(state: State<'_, AppState>) -> Result<(), String> {
    state.history.clear()
}

#[tauri::command]
fn get_pending_approval(state: State<'_, AppState>) -> Result<Option<ApprovalPayload>, String> {
    let slot = state
        .pending_approval
        .lock()
        .map_err(|_| "approval state lock poisoned".to_string())?;
    Ok(slot.as_ref().map(|p| p.payload.clone()))
}

#[tauri::command]
fn submit_approval(
    app: AppHandle,
    state: State<'_, AppState>,
    token: u64,
    approved: bool,
    button_rect: Option<ButtonRectDto>,
) -> Result<String, String> {
    if !approved {
        let tx = {
            let slot = state
                .pending_approval
                .lock()
                .map_err(|_| "approval state lock poisoned".to_string())?;
            match slot.as_ref() {
                Some(p) if p.payload.token == token => Some(p.tx.clone()),
                _ => None,
            }
        };
        if let Some(sender) = tx {
            let _ = sender.try_send(false);
        }
        return Ok("declined".into());
    }

    // Verify token matches an active approval before inspecting mouse hook state.
    let active_tx = {
        let slot = state
            .pending_approval
            .lock()
            .map_err(|_| "approval state lock poisoned".to_string())?;
        match slot.as_ref() {
            Some(p) if p.payload.token == token => p.tx.clone(),
            _ => return Err("No matching approval request is active.".into()),
        }
    };

    #[cfg(windows)]
    let verdict = {
        let Some(win) = app.get_webview_window(APPROVAL_CARD_LABEL) else {
            return Err("Approval card window is not open.".into());
        };
        let screen_rect = match compute_approve_button_screen_rect(&win, button_rect.as_ref()) {
            Ok(r) => r,
            Err(err) => {
                let msg = format!("Rejected invalid Approve click bounds: {err}");
                eprintln!("[0VR1D3] {msg}");
                let _ = app.emit(APPROVAL_WARNING_EVENT, msg.clone());
                return Err(msg);
            }
        };
        global_safety().verify_physical_click(
            &screen_rect,
            monotonic_ms(),
            PHYSICAL_CLICK_WINDOW_MS,
        )
    };
    #[cfg(not(windows))]
    let verdict = {
        let _ = (&app, &button_rect, PHYSICAL_CLICK_WINDOW_MS);
        PhysicalClickVerdict::NoPhysicalClick
    };

    match verdict {
        PhysicalClickVerdict::Accepted { .. } => {
            let _ = active_tx.try_send(true);
            Ok("accepted".into())
        }
        reason => {
            let msg = format!(
                "Ignored non-physical or invalid Approve click ({reason:?}). Use a real mouse click on Approve."
            );
            eprintln!("[0VR1D3] {msg}");
            let _ = app.emit(APPROVAL_WARNING_EVENT, msg.clone());
            Err(msg)
        }
    }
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
async fn open_command_bar(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.capture_external_hwnd();
    ensure_command_bar(&app)
}

#[tauri::command]
async fn toggle_command_bar(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    if let Some(win) = app.get_webview_window(COMMAND_BAR_LABEL) {
        if win.is_visible().unwrap_or(true) {
            win.close().map_err(|e| {
                let msg = format!("failed to close command bar: {e}");
                eprintln!("[0VR1D3] {msg}");
                msg
            })?;
            return Ok(());
        }
        state.capture_external_hwnd();
        focus_existing_window(&win);
        return Ok(());
    }
    state.capture_external_hwnd();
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
async fn open_settings(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.capture_external_hwnd();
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
                            if win.is_visible().unwrap_or(true) {
                                win.close().map_err(|e| e.to_string())
                            } else {
                                if let Some(state) = handle.try_state::<AppState>() {
                                    state.capture_external_hwnd();
                                }
                                focus_existing_window(&win);
                                Ok(())
                            }
                        } else {
                            if let Some(state) = handle.try_state::<AppState>() {
                                state.capture_external_hwnd();
                            }
                            ensure_command_bar(&handle)
                        };
                        if let Err(err) = res {
                            eprintln!("[0VR1D3] tray toggle_bar failed: {err}");
                        }
                    });
                }
                "open_settings" => {
                    tauri::async_runtime::spawn(async move {
                        if let Some(state) = handle.try_state::<AppState>() {
                            state.capture_external_hwnd();
                        }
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
            set_prefer_fastest_text,
            set_smart_auto,
            suggest_best_models,
            apply_model_suggestion,
            save_api_key,
            has_api_key,
            delete_api_key,
            test_provider_key,
            list_provider_models,
            send_typed_chat,
            start_task,
            stop_task,
            resume_task,
            get_pending_ask,
            submit_ask_reply,
            get_task_history,
            clear_task_history,
            get_pending_approval,
            submit_approval,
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

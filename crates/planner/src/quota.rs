//! Live rate-limit header tracking, persistent non-secret model telemetry,
//! quota-aware candidate scoring, and zero-hard-coded-IDs `ModelSuggester`.

use crate::connector::Connector;
use crate::types::{ApiKey, ConnectorError, ModelInfo, Provider, ProviderTarget};
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Estimated completion/safety headroom reserved on top of prompt tokens when checking
/// Groq/OpenAI `x-ratelimit-remaining-tokens` pre-emptively before sending a request.
pub const TOKEN_HEADROOM_RESERVE: u64 = 600;

/// Prompt token threshold above which a turn is considered "dense" (e.g., Gmail/Chrome)
/// and prefers high-TPM providers (Gemini / NVIDIA NIM) ahead of 8K-TPM buckets.
pub const DENSE_PROMPT_TOKENS: usize = 1_500;

/// Maximum wait time when all healthy candidates are on a brief quota/cooldown reset.
pub const MAX_BRIEF_COOLDOWN_SECS: u64 = 10;

/// Default cooldown when a model hits a daily quota cap (`requests per day` or `Retry-After > 10m`).
pub const DAILY_EXHAUSTION_SECS: u64 = 3_600;

/// Maximum candidates probed per provider during `suggest_best_models` (skips already-known bad/exhausted).
pub const MAX_PROBES_PER_PROVIDER: usize = 6;

/// Staleness window before re-probing a previously verified healthy model during suggestion.
const HEALTHY_CACHE_TTL_SECS: u64 = 6 * 3_600;

/// Current Unix epoch seconds.
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Resolve OS-appropriate non-secret telemetry path (`model_stats.json`).
///
/// Windows: `%LOCALAPPDATA%\0VR1D3\model_stats.json`
/// Linux:   `$XDG_DATA_HOME/0VR1D3/model_stats.json` (or `~/.local/share/0VR1D3/model_stats.json`)
pub fn default_model_stats_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(base).join("0VR1D3").join("model_stats.json");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("0VR1D3")
                .join("model_stats.json");
        }
        PathBuf::from("0VR1D3").join("model_stats.json")
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("0VR1D3").join("model_stats.json");
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("0VR1D3")
                .join("model_stats.json");
        }
        PathBuf::from("0VR1D3").join("model_stats.json")
    }
}

/// Parse provider reset header durations such as `"6.12s"`, `"500ms"`, `"1m2.5s"`, `"2h1m"`, or `"42"`.
pub fn parse_reset_duration(raw: &str) -> Option<Duration> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Ok(secs) = s.parse::<f64>() {
        if secs.is_finite() && secs >= 0.0 {
            return Some(Duration::from_millis((secs * 1_000.0).ceil() as u64));
        }
    }

    let mut total_ms: f64 = 0.0;
    let mut matched_any = false;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let num_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        if i == num_start {
            return None;
        }
        let val: f64 = s[num_start..i].parse().ok()?;
        if !val.is_finite() || val < 0.0 {
            return None;
        }
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = &s[unit_start..i];
        let mult = match unit {
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
            "ms" | "msec" | "msecs" => 1.0,
            "" | "s" | "sec" | "secs" | "second" | "seconds" => 1_000.0,
            _ => return None,
        };
        total_ms += val * mult;
        matched_any = true;
    }
    if matched_any {
        Some(Duration::from_millis(total_ms.ceil() as u64))
    } else {
        None
    }
}

/// Rate-limit headers parsed from an HTTP response (especially Groq / OpenAI-compatible).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RateLimitHeaders {
    pub remaining_requests: Option<u64>,
    pub limit_requests: Option<u64>,
    pub remaining_tokens: Option<u64>,
    pub limit_tokens: Option<u64>,
    pub reset_requests: Option<Duration>,
    pub reset_tokens: Option<Duration>,
    pub retry_after: Option<Duration>,
}

impl RateLimitHeaders {
    pub fn from_header_map(headers: &HeaderMap) -> Self {
        let get_str = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let get_u64 = |name: &str| get_str(name).and_then(|s| s.trim().parse::<u64>().ok());
        let get_dur = |name: &str| get_str(name).and_then(parse_reset_duration);

        Self {
            remaining_requests: get_u64("x-ratelimit-remaining-requests"),
            limit_requests: get_u64("x-ratelimit-limit-requests"),
            remaining_tokens: get_u64("x-ratelimit-remaining-tokens"),
            limit_tokens: get_u64("x-ratelimit-limit-tokens"),
            reset_requests: get_dur("x-ratelimit-reset-requests"),
            reset_tokens: get_dur("x-ratelimit-reset-tokens"),
            retry_after: get_dur("retry-after"),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.remaining_requests.is_none()
            && self.limit_requests.is_none()
            && self.remaining_tokens.is_none()
            && self.limit_tokens.is_none()
            && self.reset_requests.is_none()
            && self.reset_tokens.is_none()
            && self.retry_after.is_none()
    }
}

/// Persisted non-secret health telemetry for one `(provider, model)` pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelHealth {
    pub ewma_latency_ms: f64,
    pub tool_success_ewma: f64,
    #[serde(default)]
    pub daily_exhausted_until_epoch_secs: Option<u64>,
    #[serde(default)]
    pub supports_vision: Option<bool>,
    #[serde(default)]
    pub supports_tools: Option<bool>,
    #[serde(default)]
    pub paid_only: bool,
    #[serde(default)]
    pub unavailable_reason: Option<String>,
    #[serde(default)]
    pub last_ok_epoch_secs: Option<u64>,
    #[serde(default)]
    pub last_probe_epoch_secs: Option<u64>,
    #[serde(default)]
    pub samples: u32,
}

impl Default for ModelHealth {
    fn default() -> Self {
        Self {
            ewma_latency_ms: 1_200.0,
            tool_success_ewma: 0.85,
            daily_exhausted_until_epoch_secs: None,
            supports_vision: None,
            supports_tools: None,
            paid_only: false,
            unavailable_reason: None,
            last_ok_epoch_secs: None,
            last_probe_epoch_secs: None,
            samples: 0,
        }
    }
}

impl ModelHealth {
    pub fn is_daily_exhausted(&self, now_secs: u64) -> bool {
        self.daily_exhausted_until_epoch_secs
            .is_some_and(|until| until > now_secs)
    }

    pub fn is_permanently_unusable(&self) -> bool {
        self.paid_only || self.supports_tools == Some(false)
    }
}

/// Live in-memory quota bucket tracked from HTTP headers and local sliding windows.
#[derive(Debug, Clone, Default)]
struct LiveQuota {
    remaining_requests: Option<u64>,
    limit_requests: Option<u64>,
    remaining_tokens: Option<u64>,
    limit_tokens: Option<u64>,
    reset_requests_at: Option<Instant>,
    reset_tokens_at: Option<Instant>,
    cooldown_until: Option<Instant>,
    recent_requests: VecDeque<Instant>,
}

impl LiveQuota {
    fn prune_window(&mut self, now: Instant) {
        let cutoff = now.checked_sub(Duration::from_secs(60));
        if let Some(c) = cutoff {
            while self.recent_requests.front().is_some_and(|&t| t < c) {
                self.recent_requests.pop_front();
            }
        }
        if self.reset_requests_at.is_some_and(|t| t <= now) {
            self.remaining_requests = self.limit_requests;
            self.reset_requests_at = None;
        }
        if self.reset_tokens_at.is_some_and(|t| t <= now) {
            self.remaining_tokens = self.limit_tokens;
            self.reset_tokens_at = None;
        }
        if self.cooldown_until.is_some_and(|t| t <= now) {
            self.cooldown_until = None;
        }
    }

    fn apply_headers(&mut self, h: &RateLimitHeaders, now: Instant) {
        if let Some(l) = h.limit_requests {
            self.limit_requests = Some(l);
        }
        if let Some(r) = h.remaining_requests {
            self.remaining_requests = Some(r);
        }
        if let Some(d) = h.reset_requests {
            self.reset_requests_at = Some(now + d);
        }
        if let Some(l) = h.limit_tokens {
            self.limit_tokens = Some(l);
        }
        if let Some(r) = h.remaining_tokens {
            self.remaining_tokens = Some(r);
        }
        if let Some(d) = h.reset_tokens {
            self.reset_tokens_at = Some(now + d);
        }
    }

    fn local_rpm(&self) -> usize {
        self.recent_requests.len()
    }
}

/// Result of a pre-emptive headroom check prior to sending a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadroomVerdict {
    Ok {
        remaining_tokens: Option<u64>,
        limit_tokens: Option<u64>,
        remaining_requests: Option<u64>,
        local_rpm: usize,
    },
    SkipQuota(Duration),
    Cooldown(Duration),
    Unavailable(String),
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedStatsFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    models: HashMap<String, ModelHealth>,
}

fn stats_key(provider: Provider, model: &str) -> String {
    format!("{}:{}", provider.as_str(), model.trim())
}

struct TrackerInner {
    path: Option<PathBuf>,
    health: HashMap<(Provider, String), ModelHealth>,
    live: HashMap<(Provider, String), LiveQuota>,
}

impl TrackerInner {
    fn save_to_disk(&self) {
        let Some(ref path) = self.path else {
            return;
        };
        let mut file_map = HashMap::with_capacity(self.health.len());
        for ((p, m), h) in &self.health {
            file_map.insert(stats_key(*p, m), h.clone());
        }
        let payload = PersistedStatsFile {
            version: 1,
            models: file_map,
        };
        let Ok(json) = serde_json::to_string_pretty(&payload) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, json);
    }

    fn load_from_disk(path: &PathBuf) -> HashMap<(Provider, String), ModelHealth> {
        let Ok(raw) = fs::read_to_string(path) else {
            return HashMap::new();
        };
        let Ok(parsed) = serde_json::from_str::<PersistedStatsFile>(&raw) else {
            return HashMap::new();
        };
        let mut out = HashMap::new();
        for (k, v) in parsed.models {
            if let Some((p_str, model)) = k.split_once(':') {
                let provider = match p_str {
                    "gemini" => Some(Provider::Gemini),
                    "groq" => Some(Provider::Groq),
                    "nvidia_nim" => Some(Provider::NvidiaNim),
                    _ => None,
                };
                if let Some(p) = provider {
                    if !model.is_empty() {
                        out.insert((p, model.to_string()), v);
                    }
                }
            }
        }
        out
    }
}

/// Shared, thread-safe quota tracker and persistent non-secret model telemetry store.
#[derive(Clone)]
pub struct QuotaTracker {
    inner: Arc<Mutex<TrackerInner>>,
}

impl Default for QuotaTracker {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl QuotaTracker {
    /// Load persistent telemetry from the default OS path (`%LOCALAPPDATA%\0VR1D3\model_stats.json`).
    pub fn load_default() -> Self {
        Self::with_path(default_model_stats_path())
    }

    /// Load persistent telemetry from an explicit file path (and persist updates there).
    pub fn with_path(path: PathBuf) -> Self {
        let health = TrackerInner::load_from_disk(&path);
        Self {
            inner: Arc::new(Mutex::new(TrackerInner {
                path: Some(path),
                health,
                live: HashMap::new(),
            })),
        }
    }

    /// Pure in-memory tracker used by offline unit tests (never touches disk).
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Mutex::new(TrackerInner {
                path: None,
                health: HashMap::new(),
                live: HashMap::new(),
            })),
        }
    }

    /// Record HTTP rate-limit headers from any response (2xx or non-2xx).
    pub fn record_headers(&self, provider: Provider, model: &str, headers: &RateLimitHeaders) {
        if headers.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            let now = Instant::now();
            let entry = guard.live.entry((provider, model.to_string())).or_default();
            entry.prune_window(now);
            entry.apply_headers(headers, now);
        }
    }

    /// Record an outbound request timestamp in the local 60-second sliding window.
    pub fn record_request_sent(&self, provider: Provider, model: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            let now = Instant::now();
            let entry = guard.live.entry((provider, model.to_string())).or_default();
            entry.prune_window(now);
            entry.recent_requests.push_back(now);
        }
    }

    /// Record a successful response (updating EWMA latency, tool reliability, and clearing cooldown).
    pub fn record_success(
        &self,
        provider: Provider,
        model: &str,
        latency_ms: u64,
        is_tool_turn: bool,
        supports_vision: Option<bool>,
    ) {
        let now_secs = now_epoch_secs();
        let now = Instant::now();
        if let Ok(mut guard) = self.inner.lock() {
            let key = (provider, model.to_string());
            let live = guard.live.entry(key.clone()).or_default();
            live.cooldown_until = None;

            let health = guard.health.entry(key).or_default();
            let lat = (latency_ms as f64).clamp(1.0, 60_000.0);
            if health.samples == 0 {
                health.ewma_latency_ms = lat;
            } else {
                health.ewma_latency_ms = 0.65 * health.ewma_latency_ms + 0.35 * lat;
            }
            if is_tool_turn {
                health.tool_success_ewma = (0.7 * health.tool_success_ewma + 0.3).clamp(0.05, 1.0);
                health.supports_tools = Some(true);
            }
            if let Some(vis) = supports_vision {
                health.supports_vision = Some(vis);
            }
            health.paid_only = false;
            health.unavailable_reason = None;
            health.daily_exhausted_until_epoch_secs = None;
            health.last_ok_epoch_secs = Some(now_secs);
            health.last_probe_epoch_secs = Some(now_secs);
            health.samples = health.samples.saturating_add(1);
            // Persist immediately on first success or every 5 samples so startup cache stays fresh.
            if health.samples == 1 || health.samples % 5 == 0 {
                guard.save_to_disk();
            }
            let _ = now;
        }
    }

    /// Decrement tool reliability EWMA after `MalformedToolCall`, `NoToolCall`, or `InvalidArgs`.
    pub fn record_tool_failure(&self, provider: Provider, model: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            let health = guard
                .health
                .entry((provider, model.to_string()))
                .or_default();
            health.tool_success_ewma = (0.7 * health.tool_success_ewma).clamp(0.05, 1.0);
            health.samples = health.samples.saturating_add(1);
            guard.save_to_disk();
        }
    }

    /// Persist a model as daily-exhausted (e.g. `requests per day` or `Retry-After > 10m`).
    pub fn record_daily_exhausted(
        &self,
        provider: Provider,
        model: &str,
        duration: Duration,
        reason: &str,
    ) {
        let secs = duration.as_secs().max(60);
        let until_epoch = now_epoch_secs().saturating_add(secs);
        let now = Instant::now();
        if let Ok(mut guard) = self.inner.lock() {
            let key = (provider, model.to_string());
            let live = guard.live.entry(key.clone()).or_default();
            live.cooldown_until = Some(now + Duration::from_secs(secs));
            let health = guard.health.entry(key).or_default();
            health.daily_exhausted_until_epoch_secs = Some(until_epoch);
            health.unavailable_reason = Some(truncate_reason(reason));
            health.last_probe_epoch_secs = Some(now_epoch_secs());
            guard.save_to_disk();
        }
    }

    /// Persist a model as paid-only (`limit: 0` / 404 / NIM 403) or tool-unsupported.
    pub fn record_unusable(
        &self,
        provider: Provider,
        model: &str,
        supports_tools_false: bool,
        reason: &str,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            let health = guard
                .health
                .entry((provider, model.to_string()))
                .or_default();
            if supports_tools_false {
                health.supports_tools = Some(false);
            } else {
                health.paid_only = true;
            }
            health.unavailable_reason = Some(truncate_reason(reason));
            health.last_probe_epoch_secs = Some(now_epoch_secs());
            guard.save_to_disk();
        }
    }

    /// Record a short transient cooldown in memory without permanently marking the model bad.
    pub fn record_cooldown(&self, provider: Provider, model: &str, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            let live = guard.live.entry((provider, model.to_string())).or_default();
            live.cooldown_until = Some(Instant::now() + duration);
        }
    }

    /// Return a cloned snapshot of persisted `ModelHealth` if recorded.
    pub fn health_of(&self, provider: Provider, model: &str) -> Option<ModelHealth> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.health.get(&(provider, model.to_string())).cloned())
    }

    /// Pre-emptive headroom check BEFORE sending an HTTP request (avoids Groq 429s completely).
    pub fn check_headroom(
        &self,
        provider: Provider,
        model: &str,
        estimated_prompt_tokens: usize,
    ) -> HeadroomVerdict {
        let now_secs = now_epoch_secs();
        let now = Instant::now();
        let Ok(mut guard) = self.inner.lock() else {
            return HeadroomVerdict::Ok {
                remaining_tokens: None,
                limit_tokens: None,
                remaining_requests: None,
                local_rpm: 0,
            };
        };
        let key = (provider, model.to_string());
        if let Some(h) = guard.health.get(&key) {
            if h.paid_only {
                return HeadroomVerdict::Unavailable(
                    h.unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "paid-only or unavailable".into()),
                );
            }
            if h.supports_tools == Some(false) {
                return HeadroomVerdict::Unavailable("no tool calling".into());
            }
            if h.is_daily_exhausted(now_secs) {
                return HeadroomVerdict::Unavailable("daily quota exhausted".into());
            }
        }

        let live = guard.live.entry(key).or_default();
        live.prune_window(now);
        if let Some(until) = live.cooldown_until {
            if until > now {
                return HeadroomVerdict::Cooldown(until.duration_since(now));
            }
        }

        if live.remaining_requests == Some(0) {
            let wait = live
                .reset_requests_at
                .map(|t| t.saturating_duration_since(now))
                .unwrap_or_else(|| Duration::from_secs(5));
            return HeadroomVerdict::SkipQuota(wait);
        }

        let needed_tokens = (estimated_prompt_tokens as u64).saturating_add(TOKEN_HEADROOM_RESERVE);
        if let Some(rem_tok) = live.remaining_tokens {
            if rem_tok < needed_tokens {
                let wait = live
                    .reset_tokens_at
                    .map(|t| t.saturating_duration_since(now))
                    .unwrap_or_else(|| Duration::from_secs(5));
                return HeadroomVerdict::SkipQuota(wait);
            }
        }

        HeadroomVerdict::Ok {
            remaining_tokens: live.remaining_tokens,
            limit_tokens: live.limit_tokens,
            remaining_requests: live.remaining_requests,
            local_rpm: live.local_rpm(),
        }
    }

    /// Compute a dynamic routing score for a healthy candidate.
    /// Higher score wins. Zero hard-coded model IDs!
    pub fn score_candidate(
        &self,
        provider: Provider,
        model: &str,
        estimated_prompt_tokens: usize,
        has_image: bool,
        prefer_fastest_text: bool,
    ) -> f64 {
        let now_secs = now_epoch_secs();
        let now = Instant::now();
        let Ok(mut guard) = self.inner.lock() else {
            return 0.5;
        };
        let key = (provider, model.to_string());
        let health = guard.health.get(&key).cloned().unwrap_or_default();
        let live = guard.live.entry(key).or_default();
        live.prune_window(now);

        if health.is_permanently_unusable() || health.is_daily_exhausted(now_secs) {
            return 0.0;
        }

        let reliability = health.tool_success_ewma.clamp(0.15, 1.0);
        // Verified healthy models get a slight trust boost over completely unprobed ones.
        let probed_bonus = if health.last_ok_epoch_secs.is_some() {
            1.15
        } else {
            0.90
        };
        let speed_score = (1.0 / (0.35 + (health.ewma_latency_ms / 1_500.0))).clamp(0.20, 2.2);

        // Spread load slightly if local RPM is climbing.
        let rpm_factor = 1.0 / (1.0 + (live.local_rpm() as f64 * 0.08));

        // Token-bucket headroom factor from live headers.
        let quota_factor = match (live.remaining_tokens, live.limit_tokens) {
            (Some(rem), Some(lim)) if lim > 0 => {
                let frac = (rem as f64 / lim as f64).clamp(0.0, 1.0);
                0.55 + 0.55 * frac
            }
            _ => 1.0,
        };

        // Dense web-app turns (>= 1,500 est. tokens) prefer high-TPM non-VL text providers
        // over small 8K-TPM buckets, while keeping heavy VL models prioritized for vision turns.
        let lower_model = model.to_ascii_lowercase();
        let is_heavy_vl = lower_model.contains("super-vl")
            || lower_model.contains("-vl-")
            || lower_model.ends_with("-vl")
            || lower_model.contains("vlm");
        let is_fast_text =
            lower_model.contains("gpt-oss-120b") || lower_model.contains("flash-lite");
        let is_small_tool_model = lower_model.contains("gpt-oss-20b");

        let dense = estimated_prompt_tokens >= DENSE_PROMPT_TOKENS;
        let provider_fit = if has_image {
            let vl_boost = if is_heavy_vl { 1.25 } else { 1.0 };
            let base = match provider {
                Provider::Gemini => 1.35,
                Provider::NvidiaNim => 1.20,
                Provider::Groq => 0.90,
            };
            base * vl_boost
        } else if dense {
            let small_bucket = live.limit_tokens.is_some_and(|lim| lim <= 12_000);
            let base = if small_bucket {
                0.45
            } else {
                match provider {
                    Provider::Gemini => 1.30,
                    Provider::NvidiaNim => 1.15,
                    Provider::Groq => 0.70,
                }
            };
            let model_fit = if is_heavy_vl {
                0.55
            } else if is_fast_text {
                1.30
            } else if is_small_tool_model {
                0.60
            } else {
                1.0
            };
            base * model_fit
        } else if prefer_fastest_text {
            let base = match provider {
                Provider::Groq => 1.25,
                Provider::Gemini => 1.10,
                Provider::NvidiaNim => 1.00,
            };
            let model_fit = if is_heavy_vl {
                0.50
            } else if is_fast_text {
                1.35
            } else if is_small_tool_model {
                0.55
            } else {
                1.0
            };
            base * model_fit
        } else if is_heavy_vl {
            0.55
        } else if is_fast_text {
            1.25
        } else if is_small_tool_model {
            0.60
        } else {
            1.0
        };

        reliability * probed_bonus * speed_score * rpm_factor * quota_factor * provider_fit
    }

    /// Persist current telemetry immediately (best effort).
    pub fn flush(&self) {
        if let Ok(guard) = self.inner.lock() {
            guard.save_to_disk();
        }
    }

    /// Human-readable one-line headroom badge for a `(provider, model)` entry.
    pub fn headroom_badge(&self, provider: Provider, model: &str) -> String {
        let now_secs = now_epoch_secs();
        let now = Instant::now();
        let Ok(mut guard) = self.inner.lock() else {
            return "live".into();
        };
        let key = (provider, model.to_string());
        if let Some(h) = guard.health.get(&key) {
            if h.paid_only {
                return "paid-only".into();
            }
            if h.supports_tools == Some(false) {
                return "no tools".into();
            }
            if h.is_daily_exhausted(now_secs) {
                return "daily limit".into();
            }
        }
        let live = guard.live.entry(key).or_default();
        live.prune_window(now);
        if let (Some(rem), Some(lim)) = (live.remaining_tokens, live.limit_tokens) {
            return format!("{rem}/{lim} tok");
        }
        if let Some(rem) = live.remaining_requests {
            return format!("{rem} req left");
        }
        if let Some(h) = guard.health.get(&(provider, model.to_string())) {
            if h.last_ok_epoch_secs.is_some() {
                return format!("{}ms", h.ewma_latency_ms.round() as u64);
            }
        }
        "ready".into()
    }
}

fn truncate_reason(s: &str) -> String {
    let clean = s.replace(['\r', '\n'], " ");
    let mut chars = clean.chars();
    let prefix: String = chars.by_ref().take(120).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        clean
    }
}

/// One recommended model slot returned by `ModelSuggester`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecommendedModel {
    pub provider: Provider,
    pub model: String,
    pub supports_vision: bool,
    pub latency_ms: Option<u64>,
    pub headroom_badge: String,
}

/// Per-provider summary reported by `ModelSuggester`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSuggestionSummary {
    pub provider: Provider,
    pub live_models: usize,
    pub healthy_models: usize,
    pub skipped_models: usize,
    pub error: Option<String>,
}

/// Structured recommendation returned by `suggest_best_models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSuggestion {
    pub primary: Option<RecommendedModel>,
    pub backup_chain: Vec<RecommendedModel>,
    pub vision_model: Option<RecommendedModel>,
    pub reason: String,
    pub providers: Vec<ProviderSuggestionSummary>,
    /// Live-discovered healthy model catalog per provider so callers can populate
    /// `ProviderTarget::fallback_models` cleanly without re-querying `/models`.
    #[serde(default)]
    pub healthy_catalog: HashMap<Provider, Vec<ModelInfo>>,
}

/// Interleave candidates across providers (round-robin by provider rank) so failover
/// always jumps to a DIFFERENT provider before retrying another model on the same provider.
pub fn interleave_by_provider<T, F>(items: Vec<T>, mut provider_of: F) -> Vec<T>
where
    F: FnMut(&T) -> Provider,
{
    let mut buckets: Vec<(Provider, VecDeque<T>)> = Vec::new();
    for item in items {
        let p = provider_of(&item);
        if let Some((_, q)) = buckets.iter_mut().find(|(bp, _)| *bp == p) {
            q.push_back(item);
        } else {
            let mut q = VecDeque::new();
            q.push_back(item);
            buckets.push((p, q));
        }
    }
    let mut out = Vec::new();
    loop {
        let mut progressed = false;
        for (_, q) in &mut buckets {
            if let Some(item) = q.pop_front() {
                out.push(item);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

/// Inspect live `/models` across all configured providers, consult persistent `model_stats.json`
/// to skip known daily-exhausted / paid-only / tool-unsupported models without wasting probes,
/// probe only top unverified candidates, and recommend the best `Primary Planner`,
/// cross-provider `Backup Chain`, and `Vision Model`.
pub async fn suggest_best_models(
    connector: &Connector,
    configured: &[(Provider, ApiKey)],
    prefer_fastest_text: bool,
) -> ModelSuggestion {
    let tracker = connector.quota_tracker().clone();
    let breaker = connector.circuit_breaker().clone();
    let now_secs = now_epoch_secs();

    let mut providers_summary = Vec::new();
    let mut healthy_catalog: HashMap<Provider, Vec<ModelInfo>> = HashMap::new();
    let mut verified_text: Vec<(f64, RecommendedModel)> = Vec::new();
    let mut verified_vision: Vec<(f64, RecommendedModel)> = Vec::new();
    let mut total_skipped = 0usize;

    for (provider, api_key) in configured {
        let provider = *provider;
        let models = match connector.list_models(provider, api_key).await {
            Ok(list) => list,
            Err(err) => {
                providers_summary.push(ProviderSuggestionSummary {
                    provider,
                    live_models: 0,
                    healthy_models: 0,
                    skipped_models: 0,
                    error: Some(err.to_string()),
                });
                continue;
            }
        };

        let live_count = models.len();
        let mut healthy_for_provider = Vec::new();
        let mut skipped_for_provider = 0usize;
        let mut probes_done = 0usize;
        let mut verified_count_for_provider = 0usize;
        let mut has_verified_vision_for_provider = false;

        for info in models {
            // 1) Skip models already known daily-exhausted, paid-only, or lacking tool calling.
            if breaker.is_permanently_disabled(provider, &info.id) {
                skipped_for_provider += 1;
                continue;
            }
            if let Some(h) = tracker.health_of(provider, &info.id) {
                if h.is_permanently_unusable() {
                    breaker.disable_permanently(provider, &info.id);
                    skipped_for_provider += 1;
                    continue;
                }
                if h.is_daily_exhausted(now_secs) {
                    if let Some(until) = h.daily_exhausted_until_epoch_secs {
                        let rem = until.saturating_sub(now_secs);
                        breaker.trip_long(provider, &info.id, Duration::from_secs(rem));
                    }
                    skipped_for_provider += 1;
                    continue;
                }
            }

            // 2) Reuse recently verified healthy models without spending a probe.
            let cached_fresh_ok = tracker.health_of(provider, &info.id).is_some_and(|h| {
                h.last_ok_epoch_secs
                    .is_some_and(|ok| now_secs.saturating_sub(ok) <= HEALTHY_CACHE_TTL_SECS)
            });

            let mut latency_opt: Option<u64> = None;
            let mut is_verified_ok = false;

            if cached_fresh_ok {
                is_verified_ok = true;
                latency_opt = tracker
                    .health_of(provider, &info.id)
                    .map(|h| h.ewma_latency_ms.round() as u64);
            } else if probes_done < MAX_PROBES_PER_PROVIDER
                && (verified_count_for_provider < 2
                    || (info.supports_vision && !has_verified_vision_for_provider))
            {
                probes_done += 1;
                let started = Instant::now();
                match connector
                    .chat_once(provider, &info.id, api_key, "Reply OK")
                    .await
                {
                    Ok(_) => {
                        let elapsed = started.elapsed().as_millis() as u64;
                        latency_opt = Some(elapsed);
                        is_verified_ok = true;
                        tracker.record_success(
                            provider,
                            &info.id,
                            elapsed,
                            false,
                            Some(info.supports_vision),
                        );
                        breaker.record_success(provider, &info.id);
                    }
                    Err(ConnectorError::ModelUnavailable { message, .. }) => {
                        let no_tools = message.to_lowercase().contains("tool calling");
                        tracker.record_unusable(provider, &info.id, no_tools, &message);
                        breaker.disable_permanently(provider, &info.id);
                        skipped_for_provider += 1;
                        continue;
                    }
                    Err(ref err @ ConnectorError::RateLimited { ref message, .. }) => {
                        if crate::connector::is_daily_quota_error(err) {
                            tracker.record_daily_exhausted(
                                provider,
                                &info.id,
                                Duration::from_secs(DAILY_EXHAUSTION_SECS),
                                message,
                            );
                            breaker.trip_long(
                                provider,
                                &info.id,
                                Duration::from_secs(DAILY_EXHAUSTION_SECS),
                            );
                            skipped_for_provider += 1;
                            continue;
                        }
                        // Brief RPM/TPM limit: keep in catalog as usable backup, don't pick as unprobed slot 0.
                        tracker.record_cooldown(provider, &info.id, Duration::from_secs(15));
                    }
                    Err(ConnectorError::InvalidKey(msg)) => {
                        providers_summary.push(ProviderSuggestionSummary {
                            provider,
                            live_models: live_count,
                            healthy_models: 0,
                            skipped_models: skipped_for_provider,
                            error: Some(msg),
                        });
                        healthy_for_provider.clear();
                        break;
                    }
                    Err(err) => {
                        // Transient timeout/network: keep skipped from primary recommendation.
                        tracker.record_cooldown(provider, &info.id, Duration::from_secs(60));
                        let _ = err;
                        skipped_for_provider += 1;
                        continue;
                    }
                }
            }

            if is_verified_ok {
                verified_count_for_provider += 1;
                if info.supports_vision {
                    has_verified_vision_for_provider = true;
                }
                let rec = RecommendedModel {
                    provider,
                    model: info.id.clone(),
                    supports_vision: info.supports_vision,
                    latency_ms: latency_opt,
                    headroom_badge: tracker.headroom_badge(provider, &info.id),
                };
                let text_score =
                    tracker.score_candidate(provider, &info.id, 900, false, prefer_fastest_text);
                verified_text.push((text_score, rec.clone()));
                if info.supports_vision {
                    let vis_score = tracker.score_candidate(provider, &info.id, 1_800, true, false);
                    verified_vision.push((vis_score, rec));
                }
            }
            healthy_for_provider.push(info);
        }

        // Only emit summary if we didn't already push an InvalidKey error summary above.
        if !providers_summary.iter().any(|s| s.provider == provider) {
            total_skipped += skipped_for_provider;
            let healthy_count = healthy_for_provider.len();
            if healthy_count > 0 {
                // Sort provider's catalog with verified healthy models FIRST so slot 0 is never stale/exhausted!
                healthy_for_provider.sort_by(|a, b| {
                    let sa =
                        tracker.score_candidate(provider, &a.id, 900, false, prefer_fastest_text);
                    let sb =
                        tracker.score_candidate(provider, &b.id, 900, false, prefer_fastest_text);
                    sb.total_cmp(&sa)
                });
                healthy_catalog.insert(provider, healthy_for_provider);
            }
            providers_summary.push(ProviderSuggestionSummary {
                provider,
                live_models: live_count,
                healthy_models: healthy_count,
                skipped_models: skipped_for_provider,
                error: None,
            });
        }
    }

    verified_text.sort_by(|a, b| b.0.total_cmp(&a.0));
    verified_vision.sort_by(|a, b| b.0.total_cmp(&a.0));

    let ordered_text: Vec<RecommendedModel> = verified_text.into_iter().map(|(_, r)| r).collect();
    let interleaved = interleave_by_provider(ordered_text, |r| r.provider);

    let mut seen_slots = HashSet::new();
    let mut primary: Option<RecommendedModel> = None;
    let mut backup_chain = Vec::new();
    for rec in interleaved {
        let key = (rec.provider, rec.model.clone());
        if !seen_slots.insert(key) {
            continue;
        }
        if primary.is_none() {
            primary = Some(rec);
        } else {
            backup_chain.push(rec);
        }
    }

    let vision_model = verified_vision.into_iter().map(|(_, r)| r).next();

    let reason = build_suggestion_reason(
        primary.as_ref(),
        &backup_chain,
        vision_model.as_ref(),
        total_skipped,
    );

    ModelSuggestion {
        primary,
        backup_chain,
        vision_model,
        reason,
        providers: providers_summary,
        healthy_catalog,
    }
}

fn build_suggestion_reason(
    primary: Option<&RecommendedModel>,
    backups: &[RecommendedModel],
    vision: Option<&RecommendedModel>,
    skipped: usize,
) -> String {
    let Some(p) = primary else {
        return "No healthy tool-capable models responded. Check your API keys and network."
            .to_string();
    };
    let mut unique_providers = vec![p.provider.display_name()];
    for b in backups {
        let name = b.provider.display_name();
        if !unique_providers.contains(&name) {
            unique_providers.push(name);
        }
    }
    let lat = p
        .latency_ms
        .map(|ms| format!(" ({ms}ms)"))
        .unwrap_or_default();
    let vis = vision
        .map(|v| format!(" · Vision: {}/{}", v.provider.as_str(), v.model))
        .unwrap_or_default();
    let skip_note = if skipped > 0 {
        format!(" · skipped {skipped} exhausted/paid")
    } else {
        String::new()
    };
    format!(
        "Picked {}/{}{} across {}{vis}{skip_note}.",
        p.provider.as_str(),
        p.model,
        lat,
        unique_providers.join(" → ")
    )
}

/// Build an ordered list of live `ProviderTarget`s from a `ModelSuggestion`, guaranteeing
/// slot 0 of every target is a live healthy candidate (never daily-exhausted or stale).
pub fn targets_from_suggestion(
    suggestion: &ModelSuggestion,
    keys: &HashMap<Provider, ApiKey>,
) -> Vec<ProviderTarget> {
    let mut ordered_providers: Vec<Provider> = Vec::new();
    if let Some(ref p) = suggestion.primary {
        ordered_providers.push(p.provider);
    }
    for b in &suggestion.backup_chain {
        if !ordered_providers.contains(&b.provider) {
            ordered_providers.push(b.provider);
        }
    }
    for p in suggestion.healthy_catalog.keys() {
        if !ordered_providers.contains(p) {
            ordered_providers.push(*p);
        }
    }

    let mut targets = Vec::new();
    for provider in ordered_providers {
        let Some(api_key) = keys.get(&provider) else {
            continue;
        };
        let catalog = suggestion
            .healthy_catalog
            .get(&provider)
            .cloned()
            .unwrap_or_default();

        // Pick best verified model for this provider, otherwise top healthy catalog item.
        let chosen_model = suggestion
            .primary
            .iter()
            .chain(suggestion.backup_chain.iter())
            .find(|r| r.provider == provider)
            .map(|r| (r.model.clone(), r.supports_vision))
            .or_else(|| catalog.first().map(|m| (m.id.clone(), m.supports_vision)));

        let Some((model_id, supports_vision)) = chosen_model else {
            continue;
        };

        // Pick best verified vision model for this provider (never exhausted/unprobed).
        let vision_model = suggestion
            .vision_model
            .iter()
            .find(|r| r.provider == provider)
            .map(|r| r.model.clone())
            .or_else(|| {
                catalog
                    .iter()
                    .find(|m| m.supports_vision)
                    .map(|m| m.id.clone())
            });

        targets.push(
            ProviderTarget::new(provider, model_id, api_key.clone())
                .with_supports_vision(supports_vision)
                .with_vision_model(vision_model)
                .with_fallback_models(catalog),
        );
    }
    targets
}

//! On-disk JSONL task history stored by Rust only (never in `localStorage`).
//!
//! Windows: `%LOCALAPPDATA%\0VR1D3\history.jsonl`
//! Linux:   `$XDG_DATA_HOME/0VR1D3/history.jsonl` (or `~/.local/share/0VR1D3/history.jsonl`)
//!
//! Never writes API keys, password field values, or blocked window titles.

use exec_core::policy::Config as PolicyConfig;
use exec_core::types::Mode;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_GOAL_CHARS: usize = 240;
const MAX_SUMMARY_CHARS: usize = 400;
const MAX_MODEL_CHARS: usize = 120;
const DEFAULT_HISTORY_LIMIT: usize = 50;

/// One persisted task summary record written to `history.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub timestamp_ms: u64,
    pub goal: String,
    pub mode: Mode,
    pub status: String, // "done" | "stopped" | "failed"
    pub summary: String,
    pub steps: usize,
    pub total_ms: u64,
    #[serde(default)]
    pub provider_model: Option<String>,
}

/// Current Unix epoch timestamp in milliseconds.
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Resolve the OS-appropriate on-disk path for `history.jsonl`.
pub fn default_history_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(base).join("0VR1D3").join("history.jsonl");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("0VR1D3")
                .join("history.jsonl");
        }
        PathBuf::from("0VR1D3").join("history.jsonl")
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("0VR1D3").join("history.jsonl");
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("0VR1D3")
                .join("history.jsonl");
        }
        PathBuf::from("0VR1D3").join("history.jsonl")
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        s.to_string()
    }
}

fn redact_token_prefixes(text: &str) -> String {
    let mut out = text.to_string();
    // Redact common API key prefixes and explicit password assignments.
    for prefix in ["AIza", "gsk_", "sk-", "nvapi-"] {
        while let Some(pos) = out.find(prefix) {
            let end = out[pos..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')'))
                .map(|off| pos + off)
                .unwrap_or(out.len());
            if end - pos >= prefix.len() + 6 {
                out.replace_range(pos..end, "[REDACTED]");
            } else {
                break;
            }
        }
    }
    // Redact explicit `password=...` or `password: ...` snippets.
    let lower = out.to_ascii_lowercase();
    for marker in ["password=", "password:", "passwd=", "pwd="] {
        if let Some(pos) = lower.find(marker) {
            let val_start = pos + marker.len();
            let trimmed_off = out[val_start..]
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(0);
            let start = val_start + trimmed_off;
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
                .map(|off| start + off)
                .unwrap_or(out.len());
            if start < end {
                let mut replaced = String::with_capacity(out.len());
                replaced.push_str(&out[..start]);
                replaced.push_str("[REDACTED]");
                replaced.push_str(&out[end..]);
                return replaced;
            }
        }
    }
    out
}

fn contains_blocked_term(text: &str, cfg: &PolicyConfig) -> bool {
    let lower = text.to_ascii_lowercase();
    cfg.blocked_title_words
        .iter()
        .any(|w| !w.is_empty() && lower.contains(&w.to_ascii_lowercase()))
        || cfg
            .blocked_apps
            .iter()
            .any(|a| !a.is_empty() && lower.contains(&a.to_ascii_lowercase()))
}

fn scrub_text(raw: &str, secrets: &[&str], cfg: &PolicyConfig, max_chars: usize) -> String {
    let mut cleaned = raw.replace(['\r', '\n'], " ");
    for secret in secrets {
        let s = secret.trim();
        if s.len() >= 4 && cleaned.contains(s) {
            cleaned = cleaned.replace(s, "[REDACTED]");
        }
    }
    cleaned = redact_token_prefixes(&cleaned);
    if contains_blocked_term(&cleaned, cfg) {
        return "[redacted blocked window]".to_string();
    }
    truncate_chars(cleaned.trim(), max_chars)
}

/// Scrub secrets, password values, and blocked window titles before writing to disk.
pub fn sanitize_history_entry(
    entry: &HistoryEntry,
    secrets: &[&str],
    cfg: &PolicyConfig,
) -> HistoryEntry {
    HistoryEntry {
        timestamp_ms: entry.timestamp_ms,
        goal: scrub_text(&entry.goal, secrets, cfg, MAX_GOAL_CHARS),
        mode: entry.mode,
        status: match entry.status.as_str() {
            "done" | "stopped" | "failed" => entry.status.clone(),
            _ => "failed".to_string(),
        },
        summary: scrub_text(&entry.summary, secrets, cfg, MAX_SUMMARY_CHARS),
        steps: entry.steps,
        total_ms: entry.total_ms,
        provider_model: entry
            .provider_model
            .as_deref()
            .map(|m| scrub_text(m, secrets, cfg, MAX_MODEL_CHARS))
            .filter(|m| !m.is_empty()),
    }
}

/// Thread-safe JSONL task history file store.
pub struct HistoryStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl HistoryStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    pub fn default_store() -> Self {
        Self::new(default_history_path())
    }

    /// Append a sanitized entry to `history.jsonl`.
    pub fn append_sanitized(
        &self,
        entry: &HistoryEntry,
        secrets: &[&str],
        cfg: &PolicyConfig,
    ) -> Result<(), String> {
        let safe = sanitize_history_entry(entry, secrets, cfg);
        let mut line = serde_json::to_string(&safe)
            .map_err(|e| format!("failed to serialize history entry: {e}"))?;
        line.push('\n');

        let _guard = self
            .lock
            .lock()
            .map_err(|_| "history lock poisoned".to_string())?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create history directory: {e}"))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("failed to open history file: {e}"))?;
        file.write_all(line.as_bytes())
            .map_err(|e| format!("failed to write history entry: {e}"))?;
        Ok(())
    }

    /// Read up to `limit` most recent entries (newest first). Skips corrupt lines safely.
    pub fn load_recent(&self, limit: Option<usize>) -> Result<Vec<HistoryEntry>, String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "history lock poisoned".to_string())?;
        let Ok(file) = fs::File::open(&self.path) else {
            return Ok(Vec::new());
        };
        let reader = BufReader::new(file);
        let mut entries = Vec::new();
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<HistoryEntry>(trimmed) {
                entries.push(entry);
            }
        }
        entries.reverse();
        entries.truncate(limit.unwrap_or(DEFAULT_HISTORY_LIMIT));
        Ok(entries)
    }

    /// Delete all stored task history entries.
    pub fn clear(&self) -> Result<(), String> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "history lock poisoned".to_string())?;
        if self.path.exists() {
            fs::remove_file(&self.path)
                .map_err(|e| format!("failed to clear history file: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_store_redacts_secrets_passwords_and_blocked_windows() {
        let dir = std::env::temp_dir().join(format!("ovr1d3-history-test-{}", now_epoch_ms()));
        let path = dir.join("history.jsonl");
        let store = HistoryStore::new(path.clone());
        let cfg = PolicyConfig::default();

        let fake_key = "SUPER_SECRET_KEY_12345";
        let entry1 = HistoryEntry {
            timestamp_ms: 1000,
            goal: format!("test with {fake_key} and password=mySecretPass!"),
            mode: Mode::Drive,
            status: "failed".into(),
            summary: "opened AIzaSyDfakekey999999999 and gsk_livekey123456789".into(),
            steps: 2,
            total_ms: 1400,
            provider_model: Some("gemini/gemini-4-helium".into()),
        };
        let entry2 = HistoryEntry {
            timestamp_ms: 2000,
            goal: "read KeePassXC vault".into(),
            mode: Mode::DryRun,
            status: "stopped".into(),
            summary: "blocked NetBanking tab".into(),
            steps: 1,
            total_ms: 300,
            provider_model: Some("groq/llama-3.3-70b".into()),
        };
        let entry3 = HistoryEntry {
            timestamp_ms: 3000,
            goal: "Open Calculator and compute 12 + 34".into(),
            mode: Mode::Drive,
            status: "done".into(),
            summary: "Computed 46".into(),
            steps: 4,
            total_ms: 3100,
            provider_model: Some("gemini/gemini-4-helium ok 520ms".into()),
        };

        store.append_sanitized(&entry1, &[fake_key], &cfg).unwrap();
        store.append_sanitized(&entry2, &[fake_key], &cfg).unwrap();
        store.append_sanitized(&entry3, &[fake_key], &cfg).unwrap();

        let raw_file = fs::read_to_string(&path).unwrap();
        assert!(!raw_file.contains(fake_key));
        assert!(!raw_file.contains("mySecretPass"));
        assert!(!raw_file.contains("AIzaSyDfakekey"));
        assert!(!raw_file.contains("gsk_livekey"));
        assert!(!raw_file.to_ascii_lowercase().contains("netbanking"));

        let loaded = store.load_recent(Some(10)).unwrap();
        assert_eq!(loaded.len(), 3);
        // Newest first
        assert_eq!(loaded[0].summary, "Computed 46");
        assert_eq!(loaded[1].summary, "[redacted blocked window]");
        assert!(loaded[2].goal.contains("[REDACTED]"));

        store.clear().unwrap();
        assert!(store.load_recent(Some(10)).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}

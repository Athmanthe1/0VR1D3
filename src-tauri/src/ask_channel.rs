//! Blocking `oneshot` bridge for `Human::ask(question)` between the engine thread
//! and `CommandBarWindow`.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Default timeout for user replies to `ask_user` so engine threads never leak.
pub const ASK_TIMEOUT_SECS: u64 = 120;

/// Non-secret prompt payload displayed inline in `CommandBarWindow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskPayload {
    pub token: u64,
    pub question: String,
    pub timeout_secs: u64,
}

struct PendingAsk {
    payload: AskPayload,
    tx: oneshot::Sender<Option<String>>,
}

/// Thread-safe manager pairing one active `ask_user` question with a `oneshot` reply channel.
pub struct AskManager {
    pending: Mutex<Option<PendingAsk>>,
    next_token: AtomicU64,
}

impl Default for AskManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AskManager {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(None),
            next_token: AtomicU64::new(1),
        }
    }

    /// Register a new pending question and return its UI payload + receiver.
    pub fn begin(
        &self,
        question: impl Into<String>,
        timeout: Duration,
    ) -> Result<(AskPayload, oneshot::Receiver<Option<String>>), String> {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let payload = AskPayload {
            token,
            question: question.into(),
            timeout_secs: timeout.as_secs().max(1),
        };
        let (tx, rx) = oneshot::channel();
        let mut slot = self
            .pending
            .lock()
            .map_err(|_| "ask state lock poisoned".to_string())?;
        // Cancel any stale prior question if one existed.
        if let Some(prev) = slot.replace(PendingAsk {
            payload: payload.clone(),
            tx,
        }) {
            let _ = prev.tx.send(None);
        }
        Ok((payload, rx))
    }

    /// Return the currently pending question payload, if any.
    pub fn pending(&self) -> Result<Option<AskPayload>, String> {
        let slot = self
            .pending
            .lock()
            .map_err(|_| "ask state lock poisoned".to_string())?;
        Ok(slot.as_ref().map(|p| p.payload.clone()))
    }

    /// Deliver a reply (`Some(text)`) or cancellation (`None`) for `token`.
    pub fn respond(&self, token: u64, reply: Option<String>) -> Result<(), String> {
        let pending = {
            let mut slot = self
                .pending
                .lock()
                .map_err(|_| "ask state lock poisoned".to_string())?;
            if slot.as_ref().map(|p| p.payload.token) == Some(token) {
                slot.take()
            } else {
                None
            }
        };
        let Some(entry) = pending else {
            return Err("No matching question is currently active.".into());
        };
        let normalized = reply.and_then(|s| {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
        let _ = entry.tx.send(normalized);
        Ok(())
    }

    /// Cancel any active question (e.g., when Stop or double-`Esc` fires).
    pub fn cancel_active(&self) {
        if let Ok(mut slot) = self.pending.lock() {
            if let Some(entry) = slot.take() {
                let _ = entry.tx.send(None);
            }
        }
    }

    /// Clear slot if `token` still owns it (cleanup after timeout or cancel).
    pub fn clear_if_token(&self, token: u64) {
        if let Ok(mut slot) = self.pending.lock() {
            if slot.as_ref().map(|p| p.payload.token) == Some(token) {
                *slot = None;
            }
        }
    }

    /// Block the engine thread until the user replies, cancels, Stop fires, or `timeout` elapses.
    pub fn wait_for_answer(
        &self,
        token: u64,
        mut rx: oneshot::Receiver<Option<String>>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Option<String> {
        let deadline = Instant::now() + timeout;
        let mut result = None;
        while Instant::now() < deadline {
            if cancel.load(Ordering::SeqCst) {
                result = None;
                break;
            }
            match rx.try_recv() {
                Ok(val) => {
                    result = val;
                    break;
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    thread::sleep(remaining.min(Duration::from_millis(50)));
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    result = None;
                    break;
                }
            }
        }
        self.clear_if_token(token);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn ask_channel_delivers_answer_cancel_and_timeout() {
        let mgr = Arc::new(AskManager::new());

        // 1) Round-trip answer
        let (payload, rx) = mgr
            .begin("Which file?", Duration::from_secs(5))
            .expect("begin");
        assert_eq!(mgr.pending().unwrap().unwrap().token, payload.token);
        let mgr_sender = Arc::clone(&mgr);
        let token = payload.token;
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            mgr_sender
                .respond(token, Some("  notes.txt  ".into()))
                .expect("respond");
        });
        let ans = mgr.wait_for_answer(
            payload.token,
            rx,
            &AtomicBool::new(false),
            Duration::from_secs(5),
        );
        handle.join().unwrap();
        assert_eq!(ans.as_deref(), Some("notes.txt"));
        assert!(mgr.pending().unwrap().is_none());

        // 2) Cancel returns None immediately
        let (payload2, rx2) = mgr
            .begin("Continue?", Duration::from_secs(5))
            .expect("begin2");
        mgr.respond(payload2.token, None).expect("cancel");
        let ans2 = mgr.wait_for_answer(
            payload2.token,
            rx2,
            &AtomicBool::new(false),
            Duration::from_secs(5),
        );
        assert_eq!(ans2, None);

        // 3) Timeout returns None and clears pending slot
        let (payload3, rx3) = mgr
            .begin("Slow reply?", Duration::from_millis(60))
            .expect("begin3");
        let ans3 = mgr.wait_for_answer(
            payload3.token,
            rx3,
            &AtomicBool::new(false),
            Duration::from_millis(60),
        );
        assert_eq!(ans3, None);
        assert!(mgr.pending().unwrap().is_none());

        // 4) External cancel flag interrupts wait
        let (payload4, rx4) = mgr
            .begin("Stop test?", Duration::from_secs(5))
            .expect("begin4");
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let flag_copy = Arc::clone(&cancel_flag);
        let h4 = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            flag_copy.store(true, Ordering::SeqCst);
        });
        let ans4 = mgr.wait_for_answer(payload4.token, rx4, &cancel_flag, Duration::from_secs(5));
        h4.join().unwrap();
        assert_eq!(ans4, None);
        assert!(mgr.pending().unwrap().is_none());
    }
}

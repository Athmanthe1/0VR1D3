use crate::policy::{self, Verdict};
use crate::types::{Action, Mode, Outcome, Snapshot};
use serde::{Deserialize, Serialize};
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub const MAX_STEPS: usize = 25;
pub const MAX_FAILURES: u8 = 3;
pub const MAX_REPEATS: u8 = 3;

/// Windows side. The real one lives in the `windows-backend` crate.
pub trait Backend {
    fn observe(&mut self) -> Result<Snapshot, String>;
    fn perform(&mut self, a: &Action, s: &Snapshot, mode: Mode, cancel: &AtomicBool) -> Outcome;
}

pub struct Turn<'a> {
    pub goal: &'a str,
    pub mode: Mode,
    pub outline: &'a [String], // short plan, a guide only
    pub log: &'a [String],
    pub screen: &'a Snapshot,
    pub image: Option<&'a [u8]>,
}

/// Model side. The provider connector implements this.
pub trait Planner {
    /// Up to 6 short steps, made once. Never executed directly.
    fn outline(&mut self, _goal: &str, _screen: &Snapshot) -> Vec<String> {
        Vec::new()
    }
    fn next_action(&mut self, turn: &Turn) -> Result<Action, String>;
    /// Optional per-attempt telemetry summary for the most recent `next_action` call.
    fn last_attempt_summary(&self) -> Option<String> {
        None
    }
}

/// Per-step latency telemetry emitted to the UI without affecting safety checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepMetrics {
    pub step: usize,
    pub observe_ms: u64,
    pub llm_ms: u64,
    pub total_ms: u64,
    #[serde(default)]
    pub attempt_summary: Option<String>,
}

/// User side. Approval must come from a physical mouse click on Approve.
pub trait Human {
    fn approve(&mut self, what: &str, why: &str) -> bool;
    fn ask(&mut self, question: &str) -> Option<String>;
    fn notify(&mut self, line: &str);
    /// Blocks while the user has taken over the mouse or keyboard.
    fn wait_while_paused(&mut self) {}
    /// Optional latency telemetry callback invoked after planning each step.
    fn on_step_metrics(&mut self, _metrics: StepMetrics) {}
}

#[derive(Debug, PartialEq)]
pub enum TaskResult {
    Done(String),
    Stopped(String),
    Failed(String),
}

pub fn describe(a: &Action, s: &Snapshot) -> String {
    let name = |id: u32| {
        s.element(id)
            .map(|e| format!("{} \"{}\"", e.role, e.name))
            .unwrap_or_else(|| format!("element {id}"))
    };
    match a {
        Action::Click {
            element,
            right,
            double,
        } => format!(
            "{}{}click {} in {}",
            if *double { "double " } else { "" },
            if *right { "right " } else { "" },
            name(*element),
            s.app
        ),
        Action::SetText { element, text } => {
            format!("type {text:?} into {} in {}", name(*element), s.app)
        }
        Action::PressKeys { keys } => format!("press {keys} in {}", s.app),
        other => serde_json::to_string(other).unwrap_or_else(|_| "action".into()),
    }
}

fn screen_hash(s: &Snapshot) -> u64 {
    let mut h = DefaultHasher::new();
    (&s.app, &s.title).hash(&mut h);
    for e in &s.elements {
        (&e.role, &e.name, &e.value, e.enabled).hash(&mut h);
    }
    h.finish()
}

/// Find the same element on a newer screen. None means the screen moved on.
pub(crate) fn retarget(a: &Action, old: &Snapshot, new: &Snapshot) -> Option<Action> {
    let mut a = a.clone();
    let touches_window =
        a.target().is_some() || matches!(a, Action::PressKeys { .. } | Action::ClickPoint { .. });
    if !touches_window {
        return Some(a);
    }
    if old.app != new.app || old.title != new.title {
        return None;
    }
    if let Some(id) = a.target() {
        let before = old.element(id)?;
        let now = new.elements.iter().find(|e| {
            e.key == before.key
                && e.role == before.role
                && e.name == before.name
                && e.is_password == before.is_password
                && e.enabled
        })?;
        a.set_target(now.id);
    }
    Some(a)
}

/// Enforce the safety verdict obtained after re-reading the screen.
/// Returns `Some(log_line)` if the action must be skipped/blocked.
pub(crate) fn check_after_reread(verdict: Verdict, had_reason: bool, what: &str) -> Option<String> {
    match verdict {
        Verdict::Block(reason) => Some(format!("BLOCKED ({reason}): {what}")),
        Verdict::Ask(_) if !had_reason => Some(format!("SKIPPED, became risky: {what}")),
        _ => None,
    }
}

/// What the model is allowed to see of a blocked window: nothing.
fn redact(s: &Snapshot, c: &policy::Config) -> Snapshot {
    if policy::is_blocked_window(s, c) {
        Snapshot {
            app: "blocked".into(),
            title: "blocked window".into(),
            ..Default::default()
        }
    } else {
        s.clone()
    }
}

pub fn run(
    goal: &str,
    mode: Mode,
    backend: &mut dyn Backend,
    planner: &mut dyn Planner,
    human: &mut dyn Human,
    cfg: &policy::Config,
    cancel: &AtomicBool,
) -> TaskResult {
    let mut log: Vec<String> = Vec::new();
    let mut image: Option<Vec<u8>> = None;
    let mut failures = 0u8;
    let mut last_failure_reason: Option<String> = None;
    let mut seen: HashMap<(String, u64), u8> = HashMap::new();
    let mut unknown: HashSet<String> = HashSet::new();
    let stopped = || cancel.load(Ordering::SeqCst);
    let by_user = || TaskResult::Stopped("stopped by user".into());

    let outline: Vec<String> = Vec::new();

    for step_idx in 0..MAX_STEPS {
        human.wait_while_paused();
        if stopped() {
            return by_user();
        }
        if failures >= MAX_FAILURES {
            return TaskResult::Failed(match last_failure_reason {
                Some(ref reason) => format!("three failures in a row: {reason}"),
                None => "three failures in a row".into(),
            });
        }

        let step_start = Instant::now();
        let observe_start = Instant::now();
        let screen = match backend.observe() {
            Ok(s) => s,
            Err(e) => return TaskResult::Failed(format!("cannot read the screen: {e}")),
        };
        let observe_ms = observe_start.elapsed().as_millis() as u64;
        let visible = redact(&screen, cfg);
        let shot = image.take();
        let turn = Turn {
            goal,
            mode,
            outline: &outline,
            log: &log,
            screen: &visible,
            image: shot.as_deref(),
        };
        let llm_start = Instant::now();
        let action = match planner.next_action(&turn) {
            Ok(a) => a,
            Err(e) => return TaskResult::Failed(format!("model: {e}")),
        };
        let llm_ms = llm_start.elapsed().as_millis() as u64;
        let attempt_summary = planner.last_attempt_summary();
        human.on_step_metrics(StepMetrics {
            step: step_idx + 1,
            observe_ms,
            llm_ms,
            total_ms: step_start.elapsed().as_millis() as u64,
            attempt_summary,
        });
        if stopped() {
            return by_user();
        }

        match &action {
            Action::Finish {
                success: true,
                summary,
            } => return TaskResult::Done(summary.clone()),
            Action::Finish { summary, .. } => return TaskResult::Failed(summary.clone()),
            Action::AskUser { question } => {
                match human.ask(question) {
                    Some(reply) => log.push(format!("asked {question:?}, user said {reply:?}")),
                    None => return TaskResult::Stopped("question not answered".into()),
                }
                continue;
            }
            _ => {}
        }

        let what = describe(&action, &screen);
        if !policy::mode_allows(mode, &action) {
            let msg = format!("REFUSED in {mode:?} mode: {what}");
            human.notify(&msg);
            log.push(msg.clone());
            last_failure_reason = Some(msg);
            failures += 1;
            continue;
        }
        let repeats = seen
            .entry((what.clone(), screen_hash(&screen)))
            .or_insert(0);
        *repeats += 1;
        if *repeats >= MAX_REPEATS {
            return TaskResult::Failed(format!("repeating: {what}"));
        }

        let mut why = match policy::check(&action, &screen, cfg) {
            Verdict::Block(reason) => {
                let msg = format!("BLOCKED ({reason}): {what}");
                human.notify(&msg);
                log.push(msg.clone());
                last_failure_reason = Some(msg);
                failures += 1;
                continue;
            }
            Verdict::Ask(reason) => Some(reason),
            Verdict::Allow => None,
        };
        if unknown.contains(&what) {
            why = Some("it may already have happened");
        }
        if mode == Mode::DryRun {
            return TaskResult::Done(format!("would {what}"));
        }
        if let Some(reason) = why {
            if !human.approve(&what, reason) {
                return TaskResult::Stopped(format!("you declined: {what}"));
            }
        }

        // The model and the user both take time. Read the screen again before acting.
        let fresh = match backend.observe() {
            Ok(s) => s,
            Err(e) => return TaskResult::Failed(format!("cannot read the screen: {e}")),
        };
        let Some(action) = retarget(&action, &screen, &fresh) else {
            let msg = format!("SKIPPED, screen changed: {what}");
            human.notify(&msg);
            log.push(msg.clone());
            last_failure_reason = Some(msg);
            failures += 1;
            continue;
        };
        if let Some(msg) =
            check_after_reread(policy::check(&action, &fresh, cfg), why.is_some(), &what)
        {
            human.notify(&msg);
            log.push(msg.clone());
            last_failure_reason = Some(msg);
            failures += 1;
            continue;
        }
        if stopped() {
            return by_user();
        }

        human.notify(&what);
        match backend.perform(&action, &fresh, mode, cancel) {
            Outcome::Done(note) => {
                failures = 0;
                last_failure_reason = None;
                log.push(format!("OK: {what}. {note}"));
            }
            Outcome::Image(png) => {
                failures = 0;
                last_failure_reason = None;
                image = Some(png);
                log.push("OK: screenshot attached".into());
            }
            Outcome::NoChange => {
                let msg = format!("NO CHANGE: {what}");
                human.notify(&msg);
                log.push(msg.clone());
                last_failure_reason = Some(msg);
                failures += 1;
            }
            Outcome::Failed(e) => {
                let msg = format!("FAILED: {what}. {e}");
                human.notify(&msg);
                log.push(msg.clone());
                last_failure_reason = Some(msg);
                failures += 1;
            }
            Outcome::Unknown(e) => {
                let msg = format!("UNKNOWN, check the screen first: {what}. {e}");
                human.notify(&msg);
                log.push(msg.clone());
                last_failure_reason = Some(msg);
                failures += 1;
                unknown.insert(what.clone());
            }
        }
    }
    TaskResult::Failed("step limit reached".into())
}

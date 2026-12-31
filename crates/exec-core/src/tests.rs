use crate::engine::*;
use crate::policy::{self, Config, Verdict};
use crate::types::*;
use std::sync::atomic::{AtomicBool, Ordering};

fn el(id: u32, role: &str, name: &str) -> Element {
    Element {
        id,
        key: format!("k{id}"),
        role: role.into(),
        name: name.into(),
        enabled: true,
        ..Default::default()
    }
}
fn screen(app: &str, els: Vec<Element>) -> Snapshot {
    Snapshot {
        app: app.into(),
        title: "t".into(),
        elements: els,
        ..Default::default()
    }
}

struct Fake {
    screens: Vec<Snapshot>,
    reads: usize,
    done: Vec<Action>,
}
impl Fake {
    fn new(screens: Vec<Snapshot>) -> Self {
        Fake {
            screens,
            reads: 0,
            done: vec![],
        }
    }
}
impl Backend for Fake {
    fn observe(&mut self) -> Result<Snapshot, String> {
        let i = self.reads.min(self.screens.len() - 1);
        self.reads += 1;
        Ok(self.screens[i].clone())
    }
    fn perform(&mut self, a: &Action, _: &Snapshot, _: Mode, _: &AtomicBool) -> Outcome {
        self.done.push(a.clone());
        Outcome::Done(String::new())
    }
}
struct Always(Action, Vec<String>);
impl Planner for Always {
    fn next_action(&mut self, t: &Turn) -> Result<Action, String> {
        self.1
            .push(format!("{} {}", t.screen.app, t.screen.elements.len()));
        Ok(self.0.clone())
    }
}
struct Seq(Vec<Action>, usize);
impl Planner for Seq {
    fn next_action(&mut self, _: &Turn) -> Result<Action, String> {
        let a = self.0[self.1.min(self.0.len() - 1)].clone();
        self.1 += 1;
        Ok(a)
    }
}
struct User(bool);
impl Human for User {
    fn approve(&mut self, _: &str, _: &str) -> bool {
        self.0
    }
    fn ask(&mut self, _: &str) -> Option<String> {
        None
    }
    fn notify(&mut self, _: &str) {}
}
fn click(id: u32) -> Action {
    Action::Click {
        element: id,
        right: false,
        double: false,
    }
}
fn go(mode: Mode, b: &mut Fake, a: Action, approve: bool) -> (TaskResult, Vec<String>) {
    let mut p = Always(a, vec![]);
    let r = run(
        "goal",
        mode,
        b,
        &mut p,
        &mut User(approve),
        &Config::default(),
        &AtomicBool::new(false),
    );
    (r, p.1)
}

#[test]
fn declined_send_never_runs() {
    let mut b = Fake::new(vec![screen("outlook.exe", vec![el(1, "button", "Send")])]);
    let (r, _) = go(Mode::Drive, &mut b, click(1), false);
    assert!(matches!(r, TaskResult::Stopped(_)));
    assert!(b.done.is_empty());
}

#[test]
fn password_field_is_blocked_even_if_user_would_approve() {
    let mut p = el(1, "edit", "Password");
    p.is_password = true;
    let mut b = Fake::new(vec![screen("chrome.exe", vec![p])]);
    go(
        Mode::Drive,
        &mut b,
        Action::SetText {
            element: 1,
            text: "x".into(),
        },
        true,
    );
    assert!(b.done.is_empty());
}

#[test]
fn shell_window_is_hidden_from_the_model_and_untouchable() {
    let mut b = Fake::new(vec![screen(
        "powershell.exe",
        vec![el(1, "edit", "Console")],
    )]);
    let (_, seen) = go(
        Mode::Drive,
        &mut b,
        Action::PressKeys {
            keys: "enter".into(),
        },
        true,
    );
    assert_eq!(seen[0], "blocked 0");
    assert!(b.done.is_empty());
}

#[test]
fn background_mode_cannot_press_keys() {
    let mut b = Fake::new(vec![screen("notepad.exe", vec![])]);
    go(
        Mode::Background,
        &mut b,
        Action::PressKeys { keys: "tab".into() },
        true,
    );
    assert!(b.done.is_empty());
}

#[test]
fn repeated_action_ends_the_task() {
    let mut b = Fake::new(vec![screen("notepad.exe", vec![el(1, "button", "Bold")])]);
    let (r, _) = go(Mode::Drive, &mut b, click(1), true);
    assert!(matches!(r, TaskResult::Failed(_)));
    assert_eq!(b.done.len(), 2);
}

struct Once(u8);
impl Human for Once {
    fn approve(&mut self, _: &str, _: &str) -> bool {
        self.0 += 1;
        self.0 == 1
    }
    fn ask(&mut self, _: &str) -> Option<String> {
        None
    }
    fn notify(&mut self, _: &str) {}
}

#[test]
fn nothing_runs_if_the_button_changed_during_approval() {
    let before = screen("outlook.exe", vec![el(1, "button", "Send")]);
    let after = screen("outlook.exe", vec![el(1, "button", "Delete")]);
    // first read is the planning read, then the re-read after approval
    let mut b = Fake::new(vec![before, after]);
    let mut p = Always(click(1), vec![]);
    run(
        "g",
        Mode::Drive,
        &mut b,
        &mut p,
        &mut Once(0),
        &Config::default(),
        &AtomicBool::new(false),
    );
    assert!(b.done.is_empty());
}

#[test]
fn stop_prevents_any_action() {
    let mut b = Fake::new(vec![screen("notepad.exe", vec![el(1, "button", "Bold")])]);
    let cancel = AtomicBool::new(false);
    cancel.store(true, Ordering::SeqCst);
    let mut p = Always(click(1), vec![]);
    run(
        "g",
        Mode::Drive,
        &mut b,
        &mut p,
        &mut User(true),
        &Config::default(),
        &cancel,
    );
    assert!(b.done.is_empty());
}

#[test]
fn dry_run_executes_nothing() {
    let mut b = Fake::new(vec![screen("notepad.exe", vec![el(1, "button", "Bold")])]);
    let (r, _) = go(Mode::DryRun, &mut b, click(1), true);
    assert!(matches!(r, TaskResult::Done(_)));
    assert!(b.done.is_empty());
}

#[test]
fn risk_rules() {
    let c = Config::default();
    let np = screen(
        "notepad.exe",
        vec![el(1, "button", "Don't Save"), el(2, "button", "Postpone")],
    );
    assert!(matches!(policy::check(&click(1), &np, &c), Verdict::Ask(_)));
    assert_eq!(policy::check(&click(2), &np, &c), Verdict::Allow);
    let enter = Action::PressKeys {
        keys: "Enter".into(),
    };
    assert_eq!(policy::check(&enter, &np, &c), Verdict::Allow);
    assert!(matches!(
        policy::check(&enter, &screen("chrome.exe", vec![]), &c),
        Verdict::Ask(_)
    ));
    let run_box = Action::PressKeys {
        keys: "win+r".into(),
    };
    assert!(matches!(
        policy::check(&run_box, &np, &c),
        Verdict::Block(_)
    ));
}

#[test]
fn tool_calls_parse() {
    let a: Action = serde_json::from_str(r#"{"tool":"click","element":3}"#).unwrap();
    assert_eq!(a, click(3));
    assert!(serde_json::from_str::<Action>(r#"{"tool":"run_shell","cmd":"dir"}"#).is_err());
}

#[test]
fn programs_and_trash_ask_first() {
    let c = Config::default();
    let s = screen(
        "explorer.exe",
        vec![
            el(1, "listitem", "setup.EXE"),
            el(2, "button", "Move to Trash"),
        ],
    );
    assert!(matches!(policy::check(&click(1), &s, &c), Verdict::Ask(_)));
    assert!(matches!(policy::check(&click(2), &s, &c), Verdict::Ask(_)));
}

#[test]
fn retarget_rejects_element_that_became_password() {
    let normal = screen("chrome.exe", vec![el(1, "edit", "Search")]);
    let mut pw = el(1, "edit", "Search");
    pw.is_password = true;
    let password = screen("chrome.exe", vec![pw]);

    let set_text = Action::SetText {
        element: 1,
        text: "secret".into(),
    };
    assert!(retarget(&set_text, &normal, &password).is_none());
    assert!(retarget(&set_text, &password, &normal).is_none());

    // PointAt is allowed by policy::check even on password fields, so only retarget() stops it.
    let mut b = Fake::new(vec![normal, password]);
    let mut p = Seq(
        vec![
            Action::PointAt {
                element: 1,
                label: "here".into(),
            },
            Action::Finish {
                success: true,
                summary: "done".into(),
            },
        ],
        0,
    );
    let r = run(
        "g",
        Mode::Drive,
        &mut b,
        &mut p,
        &mut User(true),
        &Config::default(),
        &AtomicBool::new(false),
    );
    assert_eq!(r, TaskResult::Done("done".into()));
    assert!(b.done.is_empty());
}

#[test]
fn unapproved_ask_after_reread_is_blocked() {
    let what = "click button \"Save\" in notepad.exe";
    assert_eq!(
        check_after_reread(Verdict::Ask("became risky"), false, what),
        Some(format!("SKIPPED, became risky: {what}"))
    );
    assert_eq!(
        check_after_reread(Verdict::Ask("already approved"), true, what),
        None
    );
    assert_eq!(
        check_after_reread(Verdict::Block("elevated"), true, what),
        Some(format!("BLOCKED (elevated): {what}"))
    );
    assert_eq!(check_after_reread(Verdict::Allow, false, what), None);
}

#[test]
fn turn_one_skips_outline_and_emits_step_metrics() {
    struct CountingPlanner {
        outline_calls: usize,
        next_calls: usize,
        actions: std::collections::VecDeque<Action>,
    }
    impl Planner for CountingPlanner {
        fn outline(&mut self, _goal: &str, _screen: &Snapshot) -> Vec<String> {
            self.outline_calls += 1;
            vec!["unused".into()]
        }
        fn next_action(&mut self, _turn: &Turn) -> Result<Action, String> {
            self.next_calls += 1;
            self.actions
                .pop_front()
                .ok_or_else(|| "no more actions".into())
        }
    }
    struct MetricsHuman {
        metrics: Vec<StepMetrics>,
    }
    impl Human for MetricsHuman {
        fn approve(&mut self, _: &str, _: &str) -> bool {
            false
        }
        fn ask(&mut self, _: &str) -> Option<String> {
            None
        }
        fn notify(&mut self, _: &str) {}
        fn on_step_metrics(&mut self, m: StepMetrics) {
            self.metrics.push(m);
        }
    }

    // DryRun: exactly 1 observe, 0 outline calls, 1 next_action call, 1 metrics event.
    let mut dry_backend = Fake::new(vec![screen("notepad.exe", vec![el(1, "menuitem", "File")])]);
    let mut dry_planner = CountingPlanner {
        outline_calls: 0,
        next_calls: 0,
        actions: [click(1)].into(),
    };
    let mut dry_human = MetricsHuman { metrics: vec![] };
    let dry_res = run(
        "open File menu",
        Mode::DryRun,
        &mut dry_backend,
        &mut dry_planner,
        &mut dry_human,
        &Config::default(),
        &AtomicBool::new(false),
    );
    assert!(matches!(dry_res, TaskResult::Done(ref s) if s.starts_with("would ")));
    assert_eq!(dry_backend.reads, 1);
    assert_eq!(dry_planner.outline_calls, 0);
    assert_eq!(dry_planner.next_calls, 1);
    assert!(dry_backend.done.is_empty());
    assert_eq!(dry_human.metrics.len(), 1);
    assert_eq!(dry_human.metrics[0].step, 1);

    // 1-step Guide: 1 planning observe + 1 re-read observe, 0 outline calls, 1 PointAt performed.
    let mut guide_backend = Fake::new(vec![screen("notepad.exe", vec![el(1, "menuitem", "File")])]);
    let mut guide_planner = CountingPlanner {
        outline_calls: 0,
        next_calls: 0,
        actions: [
            Action::PointAt {
                element: 1,
                label: "Click File".into(),
            },
            Action::Finish {
                success: true,
                summary: "guided".into(),
            },
        ]
        .into(),
    };
    let mut guide_human = MetricsHuman { metrics: vec![] };
    let guide_res = run(
        "open File menu",
        Mode::Guide,
        &mut guide_backend,
        &mut guide_planner,
        &mut guide_human,
        &Config::default(),
        &AtomicBool::new(false),
    );
    assert_eq!(guide_res, TaskResult::Done("guided".into()));
    assert_eq!(guide_planner.outline_calls, 0);
    assert_eq!(guide_planner.next_calls, 2);
    assert_eq!(guide_backend.reads, 3); // 1 plan + 1 reread for PointAt + 1 plan for Finish
    assert_eq!(guide_backend.done.len(), 1);
    assert_eq!(guide_human.metrics.len(), 2);
}

#[test]
fn press_keys_normalizes_aliases_and_keeps_delete_asking() {
    let c = Config::default();
    let chrome = screen("chrome.exe", vec![]);
    let notepad = screen("notepad.exe", vec![]);

    assert_eq!(policy::normalize_key_chord("Esc"), "escape");
    assert_eq!(policy::normalize_key_chord("Return"), "enter");
    assert_eq!(policy::normalize_key_chord("PgUp"), "pageup");
    assert_eq!(policy::normalize_key_chord("PgDn"), "pagedown");
    assert_eq!(policy::normalize_key_chord("Del"), "delete");

    assert_eq!(
        policy::check(&Action::PressKeys { keys: "Esc".into() }, &chrome, &c),
        Verdict::Allow
    );
    assert_eq!(
        policy::check(
            &Action::PressKeys {
                keys: "PgUp".into()
            },
            &chrome,
            &c
        ),
        Verdict::Allow
    );
    assert_eq!(
        policy::check(
            &Action::PressKeys {
                keys: "PgDn".into()
            },
            &chrome,
            &c
        ),
        Verdict::Allow
    );
    assert_eq!(
        policy::check(
            &Action::PressKeys {
                keys: "Return".into()
            },
            &notepad,
            &c
        ),
        Verdict::Allow
    );
    assert!(matches!(
        policy::check(
            &Action::PressKeys {
                keys: "delete".into()
            },
            &notepad,
            &c
        ),
        Verdict::Ask(_)
    ));
    assert!(matches!(
        policy::check(&Action::PressKeys { keys: "Del".into() }, &notepad, &c),
        Verdict::Ask(_)
    ));
}

#[test]
fn ovr1d3_exe_is_blocked_and_redacted_by_default() {
    let c = Config::default();
    assert!(c.blocked_apps.iter().any(|a| a == "ovr1d3.exe"));

    let self_win = screen("ovr1d3.exe", vec![el(1, "button", "Save Key")]);
    let self_win_upper = screen("0VR1D3.EXE", vec![el(1, "button", "Approve Action")]);
    let ovr_upper = screen("OVR1D3.EXE", vec![el(1, "button", "Approve Action")]);

    assert!(policy::is_blocked_window(&self_win, &c));
    assert!(policy::is_blocked_window(&ovr_upper, &c));
    assert!(!policy::is_blocked_window(&self_win_upper, &c)); // distinct spelling; PID sets own_window

    assert!(matches!(
        policy::check(&click(1), &self_win, &c),
        Verdict::Block(_)
    ));
    assert!(matches!(
        policy::check(&click(1), &ovr_upper, &c),
        Verdict::Block(_)
    ));

    let mut b = Fake::new(vec![self_win]);
    let (_, seen) = go(Mode::Drive, &mut b, click(1), true);
    assert_eq!(seen[0], "blocked 0");
    assert!(b.done.is_empty());
}

#[test]
fn three_failures_surface_exact_last_reason() {
    struct AlwaysFail;
    impl Backend for AlwaysFail {
        fn observe(&mut self) -> Result<Snapshot, String> {
            Ok(screen("brave.exe", vec![el(1, "combobox", "To")]))
        }
        fn perform(&mut self, _: &Action, _: &Snapshot, _: Mode, _: &AtomicBool) -> Outcome {
            Outcome::Failed("covered".into())
        }
    }
    struct SetDifferentText(usize);
    impl Planner for SetDifferentText {
        fn next_action(&mut self, _: &Turn) -> Result<Action, String> {
            self.0 += 1;
            Ok(Action::SetText {
                element: 1,
                text: format!("a{}@b.com", self.0),
            })
        }
    }
    struct RecordingHuman(Vec<String>);
    impl Human for RecordingHuman {
        fn approve(&mut self, _: &str, _: &str) -> bool {
            true
        }
        fn ask(&mut self, _: &str) -> Option<String> {
            None
        }
        fn notify(&mut self, line: &str) {
            self.0.push(line.to_string());
        }
    }

    let mut b = AlwaysFail;
    let mut p = SetDifferentText(0);
    let mut h = RecordingHuman(vec![]);
    let res = run(
        "compose",
        Mode::Drive,
        &mut b,
        &mut p,
        &mut h,
        &Config::default(),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(res, TaskResult::Failed(ref msg) if msg.contains("three failures in a row") && msg.contains("covered")),
        "expected exact failure reason, got {res:?}"
    );
    assert!(h.0.iter().any(|line| line.contains("covered")));
}

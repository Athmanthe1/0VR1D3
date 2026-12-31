use crate::types::{Action, Mode, Snapshot};

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow,
    Ask(&'static str),
    Block(&'static str),
}

pub struct Config {
    pub blocked_apps: Vec<String>,        // lower case process names
    pub blocked_title_words: Vec<String>, // lower case
}

impl Default for Config {
    fn default() -> Self {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect();
        Config {
            // Shells, password managers, and 0VR1D3 itself. The user can add to this list.
            blocked_apps: v(&[
                "cmd.exe",
                "powershell.exe",
                "pwsh.exe",
                "windowsterminal.exe",
                "wt.exe",
                "conhost.exe",
                "wsl.exe",
                "mintty.exe",
                "regedit.exe",
                "keepass.exe",
                "keepassxc.exe",
                "1password.exe",
                "bitwarden.exe",
                "ovr1d3.exe",
            ]),
            blocked_title_words: v(&["netbanking", "net banking", "password manager"]),
        }
    }
}

const RISKY: &[&str] = &[
    "send",
    "delete",
    "remove",
    "erase",
    "pay",
    "buy",
    "purchase",
    "order",
    "checkout",
    "submit",
    "confirm",
    "transfer",
    "publish",
    "post",
    "share",
    "install",
    "uninstall",
    "format",
    "reset",
    "discard",
    "replace",
    "overwrite",
    "yes",
    "ok",
    "allow",
    "accept",
    "unsubscribe",
    "logout",
    "trash",
    "proceed",
    "book",
    "donate",
    "wipe",
];
const RUNNABLE: &[&str] = &[
    ".exe", ".bat", ".cmd", ".ps1", ".msi", ".vbs", ".reg", ".scr", ".lnk",
];
const RISKY_PHRASES: &[&str] = &[
    "don't save",
    "don\u{2019}t save",
    "sign out",
    "log out",
    "empty recycle bin",
];
const FREE_KEYS: &[&str] = &[
    "tab",
    "shift+tab",
    "escape",
    "up",
    "down",
    "left",
    "right",
    "pageup",
    "pagedown",
    "home",
    "end",
    "ctrl+a",
    "ctrl+c",
    "ctrl+v",
    "ctrl+f",
    "ctrl+l",
    "ctrl+t",
    "ctrl+s",
];
const ENTER_IS_SAFE_IN: &[&str] = &["notepad.exe", "calculatorapp.exe"];

pub fn is_blocked_window(s: &Snapshot, c: &Config) -> bool {
    let title = s.title.to_lowercase();
    s.own_window
        || c.blocked_apps.iter().any(|a| *a == s.app.to_lowercase())
        || c.blocked_title_words
            .iter()
            .any(|w| title.contains(w.as_str()))
}

fn risky_name(name: &str) -> bool {
    let n = name.to_lowercase();
    RISKY_PHRASES.iter().any(|p| n.contains(p))
        || n.split(|c: char| !c.is_alphanumeric())
            .any(|w| RISKY.contains(&w))
}

/// Which tools each mode may use.
pub fn mode_allows(mode: Mode, a: &Action) -> bool {
    use Action::*;
    let read_only = matches!(
        a,
        ListWindows | WaitFor { .. } | Screenshot | PointAt { .. } | AskUser { .. } | Finish { .. }
    );
    match mode {
        Mode::Drive | Mode::DryRun => true, // the engine never executes in DryRun
        Mode::Guide => read_only,
        Mode::Background => {
            read_only
                || matches!(
                    a,
                    SetText { .. }
                        | Scroll { .. }
                        | Click {
                            right: false,
                            double: false,
                            ..
                        }
                )
        }
    }
}

/// Normalize common key aliases inside a chord (e.g. `"Esc"` -> `"escape"`, `"Ctrl+Return"` -> `"ctrl+enter"`).
pub fn normalize_key_chord(keys: &str) -> String {
    keys.to_lowercase()
        .replace(' ', "")
        .split('+')
        .map(|part| match part {
            "esc" => "escape",
            "return" => "enter",
            "pgup" => "pageup",
            "pgdn" => "pagedown",
            "del" => "delete",
            other => other,
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// The model cannot mark anything as safe. Only this function decides.
pub fn check(a: &Action, s: &Snapshot, c: &Config) -> Verdict {
    use Action::*;
    use Verdict::*;
    match a {
        ListWindows | FocusWindow { .. } | WaitFor { .. } | AskUser { .. } | Finish { .. } => {
            return Allow
        }
        OpenApp { name } => {
            let n = name.to_lowercase();
            let shell = [
                "powershell",
                "cmd",
                "command prompt",
                "terminal",
                "registry",
                "windows subsystem",
                "git bash",
            ];
            return if shell.iter().any(|w| n.contains(w)) {
                Block("shells are blocked")
            } else {
                Allow
            };
        }
        OpenUrl { url } => {
            let u = url.to_lowercase();
            return if !(u.starts_with("https://") || u.starts_with("http://")) {
                Block("only web links can be opened")
            } else if u.contains('?') || u.contains('#') || u.contains('@') {
                Ask("this link carries extra data")
            } else {
                Allow
            };
        }
        _ => {}
    }
    // Everything below touches the current window.
    if is_blocked_window(s, c) {
        return Block("this window is blocked");
    }
    if s.elevated {
        return Block("administrator windows cannot be controlled");
    }
    let el = match a.target() {
        Some(id) => match s.element(id) {
            Some(e) => Some(e),
            None => return Block("no element with that number"),
        },
        None => None,
    };
    match a {
        Click { .. } => {
            let e = el.expect("checked above");
            if e.is_password {
                Block("password field")
            } else if e.name.trim().is_empty() {
                Ask("this control has no name")
            } else if risky_name(&e.name) {
                Ask("this may send, delete, pay or confirm")
            } else if RUNNABLE.iter().any(|x| e.name.to_lowercase().ends_with(x)) {
                Ask("this may run a program")
            } else {
                Allow
            }
        }
        SetText { text, .. } => {
            let e = el.expect("checked above");
            let app = s.app.to_lowercase();
            if e.is_password {
                Block("password field")
            } else if text.contains('\n') || text.contains('\r') {
                Ask("a new line can send a message")
            } else if app == "code.exe" || app == "devenv.exe" {
                Ask("editors can contain a terminal")
            } else {
                Allow
            }
        }
        PressKeys { keys } => {
            let k = normalize_key_chord(keys);
            if k.split('+').any(|p| p == "win") {
                Block("Windows key shortcuts are blocked")
            } else if FREE_KEYS.contains(&k.as_str())
                || (k == "enter" && ENTER_IS_SAFE_IN.contains(&s.app.to_lowercase().as_str()))
            {
                Allow
            } else {
                Ask("this key can confirm, send, delete or close")
            }
        }
        ClickPoint { .. } => Ask("a click by position cannot be checked"),
        _ => Allow,
    }
}

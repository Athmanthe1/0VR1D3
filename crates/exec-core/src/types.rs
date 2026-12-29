use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    DryRun,
    Guide,
    Background,
    Drive,
}

/// Physical pixels on the virtual desktop. x and y can be negative.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Element {
    pub id: u32,     // short number shown to the model, new in every snapshot
    pub key: String, // UI Automation runtime id, used to find the element again
    pub role: String,
    pub name: String,
    pub value: Option<String>, // always None for password fields
    pub enabled: bool,
    pub is_password: bool,
    pub rect: Rect,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub app: String, // process file name, lower case, e.g. "notepad.exe"
    pub title: String,
    pub elevated: bool, // window runs as administrator
    pub own_window: bool,
    pub elements: Vec<Element>,
}

impl Snapshot {
    pub fn element(&self, id: u32) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// One tool call from the model. The tool name goes in "tool", arguments beside it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    ListWindows,
    FocusWindow {
        window: u32,
    },
    OpenApp {
        name: String,
    },
    OpenUrl {
        url: String,
    },
    Click {
        element: u32,
        #[serde(default)]
        right: bool,
        #[serde(default)]
        double: bool,
    },
    SetText {
        element: u32,
        text: String,
    },
    PressKeys {
        keys: String,
    },
    Scroll {
        element: u32,
        direction: Direction,
    },
    WaitFor {
        text: String,
        seconds: u8,
    },
    Screenshot,
    ClickPoint {
        x: i32,
        y: i32,
    },
    PointAt {
        element: u32,
        label: String,
    },
    AskUser {
        question: String,
    },
    Finish {
        success: bool,
        summary: String,
    },
}

impl Action {
    pub fn target(&self) -> Option<u32> {
        match self {
            Action::Click { element, .. }
            | Action::SetText { element, .. }
            | Action::Scroll { element, .. }
            | Action::PointAt { element, .. } => Some(*element),
            _ => None,
        }
    }
    pub fn set_target(&mut self, id: u32) {
        match self {
            Action::Click { element, .. }
            | Action::SetText { element, .. }
            | Action::Scroll { element, .. }
            | Action::PointAt { element, .. } => *element = id,
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done(String),
    NoChange,
    Failed(String),
    Unknown(String), // timed out: it may or may not have happened
    Image(Vec<u8>),  // PNG of the target window only
}

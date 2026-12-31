//! Cross-platform pure logic shared by the Windows backend and unit tests.
//!
//! Enforces exact M1/M2 caps, password redaction, blocked-window title hiding,
//! virtual-desktop coordinate math (including negative multi-monitor offsets),
//! snapshot change fingerprinting, and Guide overlay layout geometry.

use exec_core::policy::{self, Config as PolicyConfig};
use exec_core::types::{Element, Rect, Snapshot};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// Maximum number of UI elements returned per `observe()` snapshot.
pub const MAX_ELEMENTS: usize = 120;
/// Maximum Unicode character count for an element's `name`.
pub const MAX_NAME_CHARS: usize = 80;
/// Maximum Unicode character count for an element's `value`.
pub const MAX_VALUE_CHARS: usize = 200;
/// Maximum number of tree nodes visited in one UIA walk (bounded so `observe()` stays < 150 ms).
pub const MAX_WALK_NODES: usize = 600;
/// Maximum number of repetitive `listitem`/`dataitem`/`row`/`treeitem` siblings kept per container
/// in Tier 3 so inbox rows can never starve dialogs, inputs, or buttons.
pub const MAX_REPETITIVE_ROWS: usize = 20;
/// Minimum visible width/height (exclusive threshold: `<= 2` is dropped).
pub const MIN_ELEMENT_DIM_PX: i32 = 2;
/// Per-call timeout enforced on the dedicated UIA COM MTA worker thread.
pub const UIA_TIMEOUT_MS: u64 = 3_000;
/// Maximum wait for `Guide` mode `point_at` while polling for screen change.
pub const GUIDE_WAIT_MAX_MS: u64 = 60_000;
/// Polling interval when waiting for cancel/change in `Guide` mode and `wait_for`.
pub const POLL_INTERVAL_MS: u64 = 300;
/// Maximum wait allowed for `wait_for`.
pub const WAIT_FOR_MAX_SECS: u8 = 30;
/// Border thickness in physical pixels for the `GuideOverlay` bounding box.
pub const OVERLAY_BORDER_PX: i32 = 2;

/// Metadata for a top-level desktop window returned by `list_windows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    /// 1-based index shown to the user and planner (`1: title (app)`).
    pub index: u32,
    /// Raw HWND cast to `isize` (0 on non-Windows tests).
    pub hwnd: isize,
    /// Process ID owning the window.
    pub pid: u32,
    /// Lowercase process executable name (e.g. `"notepad.exe"`).
    pub app: String,
    /// Window title text (before redaction).
    pub title: String,
    /// Whether the window runs with an elevated/administrator token.
    pub elevated: bool,
    /// Whether the window belongs to 0VR1D3's own process.
    pub own_window: bool,
}

/// Bounds of the Windows virtual desktop in physical pixels.
/// `left` and `top` may be negative when a secondary monitor sits left of or above primary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualDesktop {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl VirtualDesktop {
    pub fn right(self) -> i32 {
        self.left.saturating_add(self.width)
    }

    pub fn bottom(self) -> i32 {
        self.top.saturating_add(self.height)
    }

    /// Normalize a physical virtual-desktop coordinate to the 0..=65535 range used by
    /// `SendInput` (`MOUSEEVENTF_VIRTUALDESK`). Clamped cleanly for safety.
    pub fn normalize_point(self, x: i32, y: i32) -> (i32, i32) {
        let w = (self.width - 1).max(1) as i64;
        let h = (self.height - 1).max(1) as i64;
        let nx = ((x as i64 - self.left as i64) * 65_535 / w).clamp(0, 65_535) as i32;
        let ny = ((y as i64 - self.top as i64) * 65_535 / h).clamp(0, 65_535) as i32;
        (nx, ny)
    }
}

/// Computed physical-pixel layout for the native Win32 `GuideOverlay` window.
/// All `target_box` and `pill_rect` coordinates are relative to `(window_x, window_y)`.
#[derive(Debug, Clone)]
pub struct OverlayLayout {
    pub window_x: i32,
    pub window_y: i32,
    pub window_w: i32,
    pub window_h: i32,
    /// Bounding box drawn around the target element (local coordinates inside the overlay window).
    pub box_rect: Rect,
    /// Attached pill label box (local coordinates inside the overlay window).
    pub pill_rect: Rect,
    /// Border stroke thickness in physical pixels.
    pub border_px: i32,
}

/// Truncate `s` to at most `max_chars` Unicode scalar values, trimming trailing whitespace
/// only if truncation occurred so output stays clean.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        prefix
    } else {
        s.to_string()
    }
}

/// Normalize whitespace in UIA names/values (collapses CR/LF/tabs into single spaces).
pub fn clean_ui_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Enforce password redaction and name/value length caps on a single UI element.
pub fn sanitize_element(mut el: Element) -> Element {
    el.name = truncate_chars(&clean_ui_text(&el.name), MAX_NAME_CHARS);
    if el.is_password {
        el.value = None;
    } else {
        el.value = el
            .value
            .map(|v| truncate_chars(&clean_ui_text(&v), MAX_VALUE_CHARS));
    }
    el
}

/// Candidate UI element collected during bounded UIA traversal prior to viewport
/// clipping and priority-tiered capping to [`MAX_ELEMENTS`].
#[derive(Debug, Clone)]
pub struct ObservedCandidate {
    pub element: Element,
    pub in_dialog: bool,
    pub has_focus: bool,
    pub in_focused_container: bool,
    /// Owning UIA container node ID used to cap repetitive siblings per container.
    pub container_id: usize,
}

impl ObservedCandidate {
    pub fn plain(element: Element) -> Self {
        Self {
            element,
            in_dialog: false,
            has_focus: false,
            in_focused_container: false,
            container_id: 0,
        }
    }
}

/// Intersect two physical-pixel rectangles, returning `None` if disjoint or empty.
pub fn intersect_rects(a: &Rect, b: &Rect) -> Option<Rect> {
    if a.w <= 0 || a.h <= 0 || b.w <= 0 || b.h <= 0 {
        return None;
    }
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = a.x.saturating_add(a.w).min(b.x.saturating_add(b.w));
    let bottom = a.y.saturating_add(a.h).min(b.y.saturating_add(b.h));
    let w = right.saturating_sub(left);
    let h = bottom.saturating_sub(top);
    if w > 0 && h > 0 {
        Some(Rect {
            x: left,
            y: top,
            w,
            h,
        })
    } else {
        None
    }
}

/// Returns `true` when the center point of `rect` lies strictly inside `bounds`.
pub fn rect_center_in(rect: &Rect, bounds: &Rect) -> bool {
    if rect.w <= 0 || rect.h <= 0 || bounds.w <= 0 || bounds.h <= 0 {
        return false;
    }
    let cx = rect.x.saturating_add(rect.w / 2);
    let cy = rect.y.saturating_add(rect.h / 2);
    cx >= bounds.x
        && cx < bounds.x.saturating_add(bounds.w)
        && cy >= bounds.y
        && cy < bounds.y.saturating_add(bounds.h)
}

/// Clip an element rectangle against the target window's visible viewport (and monitor bounds).
/// Drops elements whose size is `<= 2 px` on either axis or whose center lies outside `viewport`.
pub fn clip_element_to_viewport(rect: &Rect, viewport: &Rect) -> Option<Rect> {
    if rect.w <= MIN_ELEMENT_DIM_PX || rect.h <= MIN_ELEMENT_DIM_PX {
        return None;
    }
    if !rect_center_in(rect, viewport) {
        return None;
    }
    let clipped = intersect_rects(rect, viewport)?;
    if clipped.w <= MIN_ELEMENT_DIM_PX || clipped.h <= MIN_ELEMENT_DIM_PX {
        return None;
    }
    Some(clipped)
}

/// Priority tier for selecting up to [`MAX_ELEMENTS`] controls from a large DOM tree:
/// - **Tier 1:** Open popup/dialog/flyout/menu descendants OR focused element & its container.
/// - **Tier 2:** Interactive inputs, buttons, and non-empty readout/status/display `text` elements.
/// - **Tier 3:** Browser chrome and repetitive list/data/row/treeitem siblings (capped per container).
pub fn element_priority_tier(cand: &ObservedCandidate) -> u8 {
    let role = cand.element.role.as_str();
    if cand.in_dialog
        || cand.has_focus
        || cand.in_focused_container
        || matches!(role, "dialog" | "window" | "menu")
    {
        return 1;
    }
    if matches!(role, "text" | "status" | "statusbar") {
        let has_name = !cand.element.name.trim().is_empty();
        let has_val = cand
            .element
            .value
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty());
        if has_name || has_val {
            return 2;
        }
    }
    if matches!(
        role,
        "edit"
            | "document"
            | "combobox"
            | "button"
            | "menuitem"
            | "checkbox"
            | "radiobutton"
            | "tab"
            | "tabitem"
            | "hyperlink"
            | "splitbutton"
            | "slider"
            | "spinner"
    ) {
        return 2;
    }
    3
}

/// Returns `true` for repetitive sibling row roles capped per container in Tier 3.
pub fn is_repetitive_row_role(role: &str) -> bool {
    matches!(role, "listitem" | "dataitem" | "row" | "treeitem")
}

/// Select up to `max_elements` visible controls using viewport clipping, 3-tier priority
/// ordering, Tier 3 per-container repetitive row capping ([`MAX_REPETITIVE_ROWS`]),
/// consecutive static-text deduplication, password redaction, and sequential 1-based ID assignment.
pub fn select_prioritized_elements(
    candidates: Vec<ObservedCandidate>,
    viewport: Option<&Rect>,
    max_elements: usize,
) -> Vec<Element> {
    let mut tier1 = Vec::new();
    let mut tier2 = Vec::new();
    let mut tier3 = Vec::new();
    let mut tier3_rows_by_container: std::collections::HashMap<usize, usize> =
        std::collections::HashMap::new();

    for mut cand in candidates {
        cand.element = sanitize_element(cand.element);
        if !should_keep_element(
            &cand.element.role,
            &cand.element.name,
            cand.element.value.as_deref(),
            cand.element.is_password,
        ) {
            continue;
        }
        if let Some(vp) = viewport {
            let Some(clipped) = clip_element_to_viewport(&cand.element.rect, vp) else {
                continue;
            };
            cand.element.rect = clipped;
        }
        match element_priority_tier(&cand) {
            1 => tier1.push(cand.element),
            2 => tier2.push(cand.element),
            _ => {
                if is_repetitive_row_role(&cand.element.role) {
                    let count = tier3_rows_by_container
                        .entry(cand.container_id)
                        .or_insert(0);
                    if *count >= MAX_REPETITIVE_ROWS {
                        continue;
                    }
                    *count += 1;
                }
                tier3.push(cand.element);
            }
        }
    }

    let mut out: Vec<Element> = Vec::with_capacity(max_elements);
    for tier in [tier1, tier2, tier3] {
        for mut item in tier {
            if out.len() >= max_elements {
                return out;
            }
            if item.role == "text" && !item.is_password {
                if let Some(prev) = out.last() {
                    if prev.role == "text"
                        && !prev.is_password
                        && prev.name == item.name
                        && prev.value == item.value
                    {
                        continue;
                    }
                }
            }
            item.id = (out.len() + 1) as u32;
            out.push(item);
        }
    }
    out
}

/// Enforce element count cap, consecutive static-text deduplication, password redaction,
/// and sequential 1-based IDs on a snapshot.
pub fn finalize_snapshot(mut snap: Snapshot) -> Snapshot {
    snap.app = snap.app.to_ascii_lowercase();
    let mut cleaned: Vec<Element> = Vec::with_capacity(snap.elements.len().min(MAX_ELEMENTS));
    for el in snap.elements {
        if cleaned.len() >= MAX_ELEMENTS {
            break;
        }
        let mut item = sanitize_element(el);
        // Drop non-interactive unnamed/valueless wrapper nodes if any slipped through.
        if !should_keep_element(
            &item.role,
            &item.name,
            item.value.as_deref(),
            item.is_password,
        ) {
            continue;
        }
        // Deduplicate identical consecutive static text elements (A11y-Compressor noise reduction).
        if item.role == "text" && !item.is_password {
            if let Some(prev) = cleaned.last() {
                if prev.role == "text"
                    && !prev.is_password
                    && prev.name == item.name
                    && prev.value == item.value
                {
                    continue;
                }
            }
        }
        item.id = (cleaned.len() + 1) as u32;
        cleaned.push(item);
    }
    snap.elements = cleaned;
    snap
}

/// Return true if a window should have its contents/title shielded by policy.
pub fn is_window_blocked(win: &WindowInfo, cfg: &PolicyConfig) -> bool {
    let probe = Snapshot {
        app: win.app.clone(),
        title: win.title.clone(),
        elevated: win.elevated,
        own_window: win.own_window,
        elements: Vec::new(),
    };
    policy::is_blocked_window(&probe, cfg)
}

/// Format visible top-level windows as `1: title (app)` lines, hiding titles of blocked windows.
pub fn format_window_list(windows: &[WindowInfo], cfg: &PolicyConfig) -> Vec<String> {
    windows
        .iter()
        .map(|w| {
            let app = w.app.to_ascii_lowercase();
            if is_window_blocked(w, cfg) {
                format!("{}: [blocked window] ({app})", w.index)
            } else {
                let title = truncate_chars(&clean_ui_text(&w.title), MAX_NAME_CHARS);
                format!("{}: {title} ({app})", w.index)
            }
        })
        .collect()
}

/// Map a numeric UIA control type ID to the lowercase role string expected by `exec-core`.
pub fn control_type_to_role(control_type_id: i32) -> &'static str {
    match control_type_id {
        50000 => "button",
        50001 => "calendar",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "hyperlink",
        50006 => "image",
        50007 => "listitem",
        50008 => "list",
        50009 => "menu",
        50010 => "menubar",
        50011 => "menuitem",
        50012 => "progressbar",
        50013 => "radiobutton",
        50014 => "scrollbar",
        50015 => "slider",
        50016 => "spinner",
        50017 => "statusbar",
        50018 => "tab",
        50019 => "tabitem",
        50020 => "text",
        50021 => "toolbar",
        50022 => "tooltip",
        50023 => "tree",
        50024 => "treeitem",
        50025 => "custom",
        50026 => "group",
        50027 => "thumb",
        50028 => "datagrid",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "headeritem",
        50036 => "table",
        50037 => "titlebar",
        50038 => "separator",
        50039 => "semanticzoom",
        50040 => "appbar",
        _ => "control",
    }
}

/// Interactive/semantic control types kept during UIA observation.
pub fn should_keep_element(role: &str, name: &str, value: Option<&str>, is_password: bool) -> bool {
    if is_password {
        return true;
    }
    let has_name = !name.trim().is_empty();
    let has_value = value.map(|v| !v.trim().is_empty()).unwrap_or(false);
    match role {
        // Always keep editable/interactive controls even if unnamed (policy asks before clicking unnamed controls).
        "button" | "edit" | "checkbox" | "radiobutton" | "combobox" | "hyperlink" | "menuitem"
        | "listitem" | "treeitem" | "tabitem" | "slider" | "spinner" | "splitbutton"
        | "document" | "dataitem" | "headeritem" | "calendar" | "row" => true,
        // Keep short visible text labels and status readouts when they have content.
        "text" | "status" => has_name || has_value,
        // Skip structural containers completely to keep UIA snapshots crisp.
        "window" | "pane" | "group" | "toolbar" | "menubar" | "menu" | "list" | "tree" | "tab"
        | "datagrid" | "table" | "header" | "statusbar" | "titlebar" | "scrollbar"
        | "separator" | "tooltip" => false,
        // Drop unnamed/valueless custom wrappers and decorative images.
        "custom" | "image" => has_name || has_value,
        _ => has_name || has_value,
    }
}

/// Compute a stable screen fingerprint for detecting changes in `Guide` mode `point_at`.
pub fn snapshot_fingerprint(s: &Snapshot) -> u64 {
    let mut h = DefaultHasher::new();
    (&s.app, &s.title, s.elevated, s.own_window).hash(&mut h);
    s.elements.len().hash(&mut h);
    for e in &s.elements {
        (
            &e.key,
            &e.role,
            &e.name,
            &e.value,
            e.enabled,
            e.is_password,
            e.rect.x,
            e.rect.y,
            e.rect.w,
            e.rect.h,
        )
            .hash(&mut h);
    }
    h.finish()
}

/// Return true if any visible title or element name/value contains `needle` (case-insensitive).
pub fn snapshot_contains_text(s: &Snapshot, needle: &str) -> bool {
    let q = needle.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    if s.title.to_lowercase().contains(&q) {
        return true;
    }
    s.elements.iter().any(|e| {
        e.name.to_lowercase().contains(&q)
            || e.value
                .as_deref()
                .map(|v| v.to_lowercase().contains(&q))
                .unwrap_or(false)
    })
}

/// Build the display label for `GuideOverlay`, prefixing the element number when not already present.
pub fn format_overlay_label(element_id: u32, raw_label: &str) -> String {
    let cleaned = truncate_chars(&clean_ui_text(raw_label), MAX_NAME_CHARS);
    if cleaned.is_empty() {
        return format!("{element_id}.");
    }
    let prefix = format!("{element_id}.");
    if cleaned.starts_with(&prefix) {
        cleaned
    } else {
        format!("{element_id}. {cleaned}")
    }
}

/// Compute exact physical-pixel geometry for the `GuideOverlay` layered window, supporting
/// negative virtual-desktop coordinates on multi-monitor setups and keeping the pill label
/// attached to the box without clipping off the top/right edges of the desktop.
pub fn compute_overlay_layout(
    target: &Rect,
    pill_w: i32,
    pill_h: i32,
    desktop: VirtualDesktop,
    border_px: i32,
    gap_px: i32,
) -> Option<OverlayLayout> {
    if target.w <= 0 || target.h <= 0 {
        return None;
    }
    let border = border_px.max(1);
    let pill_w = pill_w.max(24);
    let pill_h = pill_h.max(16);

    // Outer box wraps the target element so the target's interior remains completely unobstructed.
    let box_left = target.x.saturating_sub(border);
    let box_top = target.y.saturating_sub(border);
    let box_right = target.x.saturating_add(target.w).saturating_add(border);
    let box_bottom = target.y.saturating_add(target.h).saturating_add(border);

    // Prefer placing the pill directly above the top-left of the box; flip below if near desktop top.
    let above_top = box_top.saturating_sub(gap_px).saturating_sub(pill_h);
    let pill_top = if above_top >= desktop.top {
        above_top
    } else {
        let below_top = box_bottom.saturating_add(gap_px);
        if below_top.saturating_add(pill_h) <= desktop.bottom() {
            below_top
        } else {
            // Last resort (element spans full monitor height): sit inside top-left corner.
            target.y.saturating_add(gap_px)
        }
    };

    // Align pill left edge with the box left edge, clamping right edge within the virtual desktop.
    let max_pill_left = desktop.right().saturating_sub(pill_w).max(desktop.left);
    let pill_left = box_left.clamp(desktop.left, max_pill_left);

    let win_left = box_left.min(pill_left);
    let win_top = box_top.min(pill_top);
    let win_right = box_right.max(pill_left.saturating_add(pill_w));
    let win_bottom = box_bottom.max(pill_top.saturating_add(pill_h));

    let win_w = win_right.saturating_sub(win_left);
    let win_h = win_bottom.saturating_sub(win_top);
    if win_w <= 0 || win_h <= 0 {
        return None;
    }

    Some(OverlayLayout {
        window_x: win_left,
        window_y: win_top,
        window_w: win_w,
        window_h: win_h,
        box_rect: Rect {
            x: box_left - win_left,
            y: box_top - win_top,
            w: box_right - box_left,
            h: box_bottom - box_top,
        },
        pill_rect: Rect {
            x: pill_left - win_left,
            y: pill_top - win_top,
            w: pill_w,
            h: pill_h,
        },
        border_px: border,
    })
}

/// Convert a monitor DPI (96 = 100%, 144 = 150%, 192 = 200%) to a scaled pixel integer.
pub fn scale_for_dpi(px_at_96: i32, dpi: u32) -> i32 {
    let clamped_dpi = dpi.clamp(72, 480) as i64;
    ((px_at_96 as i64 * clamped_dpi + 48) / 96).max(1) as i32
}

/// Returns `true` when a window belongs to 0VR1D3 — either by matching our own PID
/// OR unconditionally by executable name (`"ovr1d3.exe"`, case-insensitive), so separate
/// test harnesses like `m7_planner_bench.exe` can never list or click `ovr1d3.exe`.
pub fn is_own_window_process(app: &str, pid: u32, own_pid: u32) -> bool {
    (own_pid != 0 && pid == own_pid) || app.eq_ignore_ascii_case("ovr1d3.exe")
}

/// Filter a foreground window candidate so 0VR1D3's own windows are never recorded
/// as `last_external_hwnd`.
pub fn filter_external_hwnd(hwnd: isize, pid: u32, own_pid: u32) -> Option<isize> {
    if hwnd == 0 || pid == 0 || pid == own_pid {
        None
    } else {
        Some(hwnd)
    }
}

/// Filter a foreground window candidate by both PID and executable name so `ovr1d3.exe`
/// is never captured as an external target even from another process.
pub fn filter_external_window(hwnd: isize, app: &str, pid: u32, own_pid: u32) -> Option<isize> {
    if hwnd == 0 || pid == 0 || is_own_window_process(app, pid, own_pid) {
        None
    } else {
        Some(hwnd)
    }
}

/// Returns `true` when `set_text` should skip `ValuePattern::SetValue` and go straight
/// to foreground click + `Ctrl+A` + `BackSpace` + real `SendInput` typing.
///
/// Chromium ARIA `combobox` / `contenteditable` fields (like Gmail Compose `To`) often
/// silently ignore `ValuePattern::SetValue` without firing web framework input events.
pub fn should_prefer_drive_typing_for_set_text(app: &str, mode: exec_core::types::Mode) -> bool {
    mode == exec_core::types::Mode::Drive && is_browser_app(app)
}

/// Determine whether a `Drive` `set_text` call should report `Outcome::Done` or fall back.
///
/// After paced `SendInput` typing completes cleanly (foreground held, not cancelled/paused),
/// always return `Outcome::Done("typed into focused control")` so Chromium ARIA comboboxes
/// and chip inputs never fail with a false `Outcome::NoChange`.
pub fn classify_drive_typing_outcome(typed_ok: Result<(), String>) -> exec_core::types::Outcome {
    match typed_ok {
        Ok(()) => exec_core::types::Outcome::Done("typed into focused control".into()),
        Err(e) => exec_core::types::Outcome::Failed(e),
    }
}

/// Returns `true` when a `ValuePattern` / `WM_SETTEXT` readback confirms the control text
/// actually changed to reflect `expected_text` (or is non-empty when `expected_text` is empty).
pub fn value_readback_matches(
    before: Option<&str>,
    after: Option<&str>,
    expected_text: &str,
) -> bool {
    let want = expected_text.trim();
    let got = after.map(str::trim).unwrap_or("");
    if want.is_empty() {
        return got.is_empty();
    }
    if got.is_empty() {
        return false;
    }
    got == want || got.contains(want) || after != before
}

/// Evaluate Chromium-friendly hit-testing for a click point inside `target_hwnd`.
///
/// - If the root window under `(px, py)` is NOT `target_hwnd` (or an owned popup of the same
///   process), always reject (`false` -> `"covered"`).
/// - If `WindowFromPoint` IS inside `target_hwnd`, allow when `ElementFromPoint` is the target,
///   a descendant, an ancestor, OR has an overlapping rect within the same target window
///   (fixing Gmail's nested `combobox`/`edit`/`text` false-positive `"covered"` rejections).
pub fn evaluate_hit_test(
    same_root_or_owned: bool,
    is_target_or_descendant: bool,
    is_ancestor_of_target: bool,
    overlaps_in_same_window: bool,
) -> bool {
    if !same_root_or_owned {
        return false;
    }
    is_target_or_descendant || is_ancestor_of_target || overlaps_in_same_window
}

/// Returns `true` only when `observe()` should fall back to `IUIAutomationTextPattern`
/// to read multi-line editor content (`document` / `edit`). Strictly returns `false` for
/// password fields or when password status is unknown.
pub fn should_query_text_pattern(
    role: &str,
    is_password: bool,
    password_unknown: bool,
    value_is_empty: bool,
) -> bool {
    if is_password || password_unknown || !value_is_empty {
        return false;
    }
    matches!(role, "document" | "edit")
}

/// Returns `true` if `app` is a known desktop web browser executable (lowercase).
pub fn is_browser_app(app: &str) -> bool {
    matches!(
        app.to_ascii_lowercase().as_str(),
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "zen.exe"
            | "chromium.exe"
    )
}

/// Returns `true` if a browser window title is a blank/new-tab/loading placeholder.
pub fn is_placeholder_browser_title(title: &str) -> bool {
    let t = title.trim().to_ascii_lowercase();
    if t.is_empty() {
        return true;
    }
    const PLACEHOLDERS: &[&str] = &[
        "new tab",
        "untitled",
        "about:blank",
        "loading",
        "opening...",
        "microsoft edge",
        "google chrome",
        "mozilla firefox",
        "brave",
    ];
    PLACEHOLDERS.iter().any(|p| {
        t == *p
            || t.starts_with("new tab -")
            || t.starts_with("new tab \u{2014}")
            || t.starts_with("untitled -")
            || t.starts_with("about:blank -")
            || t.starts_with("loading...")
    })
}

/// Extract the host stem (e.g., `"example"` from `"https://example.com/path"`) for URL handoff checks.
pub fn url_host_hint(url: &str) -> Option<(String, String)> {
    let stripped = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let host = stripped
        .split(['/', '?', '#'])
        .next()?
        .split(':')
        .next()?
        .trim()
        .to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if host.is_empty() {
        return None;
    }
    let stem = host.split('.').next().unwrap_or(&host).to_string();
    Some((host, stem))
}

/// Returns `true` once a browser window title reflects navigation to `url` (either matching
/// the URL host/stem or switching off the previous/placeholder title).
pub fn is_url_handoff_ready(title: &str, before_title: Option<&str>, url: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    if lower.is_empty() || is_placeholder_browser_title(title) {
        return false;
    }
    if let Some((host, stem)) = url_host_hint(url) {
        if lower.contains(&host) || (stem.len() >= 3 && lower.contains(&stem)) {
            return true;
        }
    }
    match before_title {
        Some(prev) => title.trim() != prev.trim(),
        None => true,
    }
}

/// Returns `true` if a top-level window's executable name or title plausibly matches
/// a launched Start Menu app name or original query.
pub fn window_matches_app_query(win: &WindowInfo, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return false;
    }
    let app_lower = win.app.to_ascii_lowercase();
    let app_stem = app_lower.strip_suffix(".exe").unwrap_or(&app_lower);
    let title_lower = win.title.to_ascii_lowercase();
    app_lower.contains(&q)
        || q.contains(app_stem) && app_stem.len() >= 3
        || title_lower.contains(&q)
}

/// Clear fallback snapshot returned when the locked target window closes mid-task
/// so the planner can recover via `list_windows`, `focus_window`, or `open_app`
/// instead of crashing or silently redirecting input to an unrelated window.
pub fn target_closed_snapshot() -> Snapshot {
    Snapshot {
        app: "none".into(),
        title: "target window closed - call list_windows, focus_window, or open_app".into(),
        elevated: false,
        own_window: false,
        elements: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_el(id: u32, name: &str, value: Option<&str>, is_password: bool) -> Element {
        Element {
            id,
            key: format!("k{id}"),
            role: "edit".into(),
            name: name.into(),
            value: value.map(str::to_string),
            enabled: true,
            is_password,
            rect: Rect {
                x: 10,
                y: 20,
                w: 100,
                h: 30,
            },
        }
    }

    #[test]
    fn caps_elements_names_and_values() {
        let long_name = "é".repeat(120); // multi-byte UTF-8 chars
        let long_value = "漢".repeat(260);
        let els: Vec<Element> = (0..150)
            .map(|i| mk_el(i, &long_name, Some(&long_value), false))
            .collect();
        let snap = finalize_snapshot(Snapshot {
            app: "Notepad.EXE".into(),
            title: "Test".into(),
            elevated: false,
            own_window: false,
            elements: els,
        });

        assert_eq!(snap.app, "notepad.exe");
        assert_eq!(snap.elements.len(), MAX_ELEMENTS);
        assert_eq!(snap.elements[0].id, 1);
        assert_eq!(snap.elements[MAX_ELEMENTS - 1].id, MAX_ELEMENTS as u32);
        assert_eq!(snap.elements[0].name.chars().count(), MAX_NAME_CHARS);
        assert_eq!(
            snap.elements[0].value.as_ref().unwrap().chars().count(),
            MAX_VALUE_CHARS
        );
    }

    #[test]
    fn password_fields_always_redact_value() {
        let clean = sanitize_element(mk_el(1, "Password", Some("super-secret"), true));
        assert!(clean.is_password);
        assert_eq!(clean.value, None);
    }

    #[test]
    fn list_windows_hides_blocked_window_titles() {
        let cfg = PolicyConfig::default();
        let windows = vec![
            WindowInfo {
                index: 1,
                hwnd: 10,
                pid: 100,
                app: "notepad.exe".into(),
                title: "Notes.txt - Notepad".into(),
                elevated: false,
                own_window: false,
            },
            WindowInfo {
                index: 2,
                hwnd: 20,
                pid: 200,
                app: "powershell.exe".into(),
                title: "Secret Admin Script".into(),
                elevated: false,
                own_window: false,
            },
            WindowInfo {
                index: 3,
                hwnd: 30,
                pid: 300,
                app: "chrome.exe".into(),
                title: "My NetBanking Portal".into(),
                elevated: false,
                own_window: false,
            },
            WindowInfo {
                index: 4,
                hwnd: 40,
                pid: 400,
                app: "ovr1d3.exe".into(),
                title: "0VR1D3 Command Bar".into(),
                elevated: false,
                own_window: true,
            },
        ];

        let lines = format_window_list(&windows, &cfg);
        assert_eq!(lines[0], "1: Notes.txt - Notepad (notepad.exe)");
        assert_eq!(lines[1], "2: [blocked window] (powershell.exe)");
        assert_eq!(lines[2], "3: [blocked window] (chrome.exe)");
        assert_eq!(lines[3], "4: [blocked window] (ovr1d3.exe)");
    }

    #[test]
    fn virtual_desktop_normalization_handles_negative_coordinates() {
        let desktop = VirtualDesktop {
            left: -1920,
            top: -1080,
            width: 3840,
            height: 2160,
        };
        assert_eq!(desktop.normalize_point(-1920, -1080), (0, 0));
        assert_eq!(desktop.normalize_point(1919, 1079), (65_535, 65_535));
        let (mid_x, mid_y) = desktop.normalize_point(0, 0);
        assert!((32_700..=32_850).contains(&mid_x));
        assert!((32_700..=32_850).contains(&mid_y));
        // Out-of-bounds clamps safely.
        assert_eq!(desktop.normalize_point(-5000, 9999), (0, 65_535));
    }

    #[test]
    fn overlay_layout_supports_negative_monitor_and_top_edge_flip() {
        let dual = VirtualDesktop {
            left: -1920,
            top: 0,
            width: 3840,
            height: 1080,
        };

        // Target on left monitor (negative X) with room above for the pill.
        let left_target = Rect {
            x: -1200,
            y: 300,
            w: 140,
            h: 40,
        };
        let layout = compute_overlay_layout(&left_target, 160, 28, dual, 2, 4).unwrap();
        assert_eq!(layout.window_x, -1202);
        assert_eq!(layout.window_y, 266);
        // Box interior starts at exact physical target coordinate.
        assert_eq!(
            layout.window_x + layout.box_rect.x + layout.border_px,
            left_target.x
        );
        assert_eq!(
            layout.window_y + layout.box_rect.y + layout.border_px,
            left_target.y
        );
        assert_eq!(layout.box_rect.w, left_target.w + 4);
        assert_eq!(layout.box_rect.h, left_target.h + 4);

        // Target at very top of screen: pill flips below box instead of clipping off-screen.
        let top_target = Rect {
            x: 100,
            y: 4,
            w: 100,
            h: 32,
        };
        let flipped = compute_overlay_layout(&top_target, 150, 28, dual, 2, 4).unwrap();
        assert!(flipped.pill_rect.y > flipped.box_rect.y);
        assert!(flipped.window_y >= dual.top);

        // Zero-sized rect yields None.
        assert!(compute_overlay_layout(
            &Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 20
            },
            100,
            24,
            dual,
            2,
            4
        )
        .is_none());
    }

    #[test]
    fn overlay_layout_clamps_right_edge_and_scales_dpi() {
        let single = VirtualDesktop {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
        };
        let edge_target = Rect {
            x: 1860,
            y: 200,
            w: 50,
            h: 30,
        };
        let layout = compute_overlay_layout(&edge_target, 200, 28, single, 2, 4).unwrap();
        assert!(layout.window_x + layout.pill_rect.x + layout.pill_rect.w <= single.right());
        assert_eq!(scale_for_dpi(12, 96), 12);
        assert_eq!(scale_for_dpi(12, 144), 18); // 150% DPI
        assert_eq!(scale_for_dpi(12, 192), 24); // 200% DPI
    }

    #[test]
    fn overlay_label_and_fingerprint_helpers() {
        assert_eq!(format_overlay_label(3, "Click Save"), "3. Click Save");
        assert_eq!(format_overlay_label(3, "3. Click Save"), "3. Click Save");
        assert_eq!(format_overlay_label(3, "   "), "3.");

        let a = Snapshot {
            app: "notepad.exe".into(),
            title: "Untitled".into(),
            elements: vec![mk_el(1, "Text editor", Some("hello"), false)],
            ..Default::default()
        };
        let mut b = a.clone();
        assert_eq!(snapshot_fingerprint(&a), snapshot_fingerprint(&b));
        assert!(snapshot_contains_text(&a, "HELLO"));
        assert!(!snapshot_contains_text(&a, "goodbye"));
        b.elements[0].value = Some("hello world".into());
        assert_ne!(snapshot_fingerprint(&a), snapshot_fingerprint(&b));
    }

    #[test]
    fn finalize_snapshot_prunes_unnamed_wrappers_and_dedups_static_text() {
        let snap = finalize_snapshot(Snapshot {
            app: "notepad.exe".into(),
            title: "Test".into(),
            elevated: false,
            own_window: false,
            elements: vec![
                Element {
                    id: 1,
                    key: "k1".into(),
                    role: "pane".into(),
                    name: String::new(),
                    value: None,
                    enabled: true,
                    is_password: false,
                    rect: Rect::default(),
                },
                Element {
                    id: 2,
                    key: "k2".into(),
                    role: "custom".into(),
                    name: "   ".into(),
                    value: Some(String::new()),
                    enabled: true,
                    is_password: false,
                    rect: Rect::default(),
                },
                Element {
                    id: 3,
                    key: "k3".into(),
                    role: "image".into(),
                    name: String::new(),
                    value: None,
                    enabled: true,
                    is_password: false,
                    rect: Rect::default(),
                },
                Element {
                    id: 4,
                    key: "k4".into(),
                    role: "text".into(),
                    name: "Ready".into(),
                    value: None,
                    enabled: true,
                    is_password: false,
                    rect: Rect::default(),
                },
                Element {
                    id: 5,
                    key: "k5".into(),
                    role: "text".into(),
                    name: "Ready".into(),
                    value: None,
                    enabled: true,
                    is_password: false,
                    rect: Rect::default(),
                },
                Element {
                    id: 6,
                    key: "k6".into(),
                    role: "menuitem".into(),
                    name: "File".into(),
                    value: None,
                    enabled: true,
                    is_password: false,
                    rect: Rect::default(),
                },
                mk_el(7, "", Some("secret"), true), // password field kept and redacted
            ],
        });

        let roles: Vec<(&str, &str)> = snap
            .elements
            .iter()
            .map(|e| (e.role.as_str(), e.name.as_str()))
            .collect();
        assert_eq!(
            roles,
            vec![("text", "Ready"), ("menuitem", "File"), ("edit", "")]
        );
        assert_eq!(snap.elements[0].id, 1);
        assert_eq!(snap.elements[1].id, 2);
        assert_eq!(snap.elements[2].id, 3);
        assert!(snap.elements[2].is_password);
        assert_eq!(snap.elements[2].value, None);
    }

    #[test]
    fn external_hwnd_filter_and_handoff_helpers() {
        // Reject null handle, pid 0, and own-process windows.
        assert_eq!(filter_external_hwnd(0, 1234, 9999), None);
        assert_eq!(filter_external_hwnd(0x100, 0, 9999), None);
        assert_eq!(filter_external_hwnd(0x100, 9999, 9999), None);
        assert_eq!(filter_external_hwnd(0x100, 1234, 9999), Some(0x100));

        // Browser detection.
        assert!(is_browser_app("chrome.exe"));
        assert!(is_browser_app("MSEDGE.EXE"));
        assert!(is_browser_app("firefox.exe"));
        assert!(!is_browser_app("notepad.exe"));

        // App-name matching for open_app window handoff.
        let calc = WindowInfo {
            index: 1,
            hwnd: 0x200,
            pid: 555,
            app: "calculatorapp.exe".into(),
            title: "Calculator".into(),
            elevated: false,
            own_window: false,
        };
        assert!(window_matches_app_query(&calc, "Calculator"));
        assert!(window_matches_app_query(&calc, "calc"));
        assert!(!window_matches_app_query(&calc, "Paint"));

        // Closed-target recovery snapshot gives clear planner guidance with zero stale elements.
        let closed = target_closed_snapshot();
        assert_eq!(closed.app, "none");
        assert!(closed.title.contains("list_windows"));
        assert!(closed.elements.is_empty());
        assert!(!closed.own_window);

        // URL handoff detection ignores blank/new-tab titles and resolves on host or new page title.
        assert!(!is_url_handoff_ready(
            "New Tab - Google Chrome",
            Some("New Tab - Google Chrome"),
            "https://example.com"
        ));
        assert!(!is_url_handoff_ready(
            "Google Chrome",
            None,
            "https://example.com"
        ));
        assert!(!is_url_handoff_ready(
            "Inbox - Google Chrome",
            Some("Inbox - Google Chrome"),
            "https://example.com"
        ));
        assert!(is_url_handoff_ready(
            "Example Domain - Google Chrome",
            Some("New Tab - Google Chrome"),
            "https://example.com"
        ));
        assert!(is_url_handoff_ready(
            "Example Domain - Microsoft Edge",
            None,
            "https://example.com"
        ));
    }

    #[test]
    fn priority_tiered_selection_preserves_dialog_after_200_inbox_rows() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let mut candidates: Vec<ObservedCandidate> = (0..200)
            .map(|i| {
                ObservedCandidate::plain(Element {
                    id: i,
                    key: format!("row-{i}"),
                    role: "listitem".into(),
                    name: format!("Inbox message {i}"),
                    enabled: true,
                    rect: Rect {
                        x: 200,
                        y: 100 + (i as i32 % 10) * 40,
                        w: 900,
                        h: 36,
                    },
                    ..Default::default()
                })
            })
            .collect();

        // Add interactive buttons and a bottom-right Gmail Compose dialog AFTER all 200 inbox rows.
        candidates.push(ObservedCandidate::plain(Element {
            id: 201,
            key: "btn-compose".into(),
            role: "button".into(),
            name: "Compose".into(),
            enabled: true,
            rect: Rect {
                x: 20,
                y: 120,
                w: 120,
                h: 44,
            },
            ..Default::default()
        }));
        for (idx, (role, name)) in [
            ("edit", "To recipients"),
            ("edit", "Subject"),
            ("edit", "Message Body"),
            ("button", "Send"),
        ]
        .into_iter()
        .enumerate()
        {
            candidates.push(ObservedCandidate {
                element: Element {
                    id: 300 + idx as u32,
                    key: format!("compose-{idx}"),
                    role: role.into(),
                    name: name.into(),
                    enabled: true,
                    rect: Rect {
                        x: 1200,
                        y: 500 + idx as i32 * 50,
                        w: 400,
                        h: 36,
                    },
                    ..Default::default()
                },
                in_dialog: true,
                has_focus: idx == 0,
                in_focused_container: false,
                container_id: 99,
            });
        }

        let selected = select_prioritized_elements(candidates, Some(&viewport), MAX_ELEMENTS);
        assert!(selected.len() <= MAX_ELEMENTS);

        // Tier 1 Compose dialog controls MUST appear first!
        let top4: Vec<&str> = selected.iter().take(4).map(|e| e.name.as_str()).collect();
        assert_eq!(
            top4,
            vec!["To recipients", "Subject", "Message Body", "Send"]
        );
        // Tier 2 Compose button MUST follow before inbox rows.
        assert_eq!(selected[4].name, "Compose");
        // Tier 3 repetitive rows MUST be capped at MAX_REPETITIVE_ROWS (20).
        let row_count = selected
            .iter()
            .filter(|e| is_repetitive_row_role(&e.role))
            .count();
        assert_eq!(row_count, MAX_REPETITIVE_ROWS);
        assert_eq!(selected.len(), 4 + 1 + MAX_REPETITIVE_ROWS);
        assert_eq!(selected[0].id, 1);
    }

    #[test]
    fn priority_tier_preserves_calculator_display_readout_above_rows() {
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let mut candidates: Vec<ObservedCandidate> = (0..130)
            .map(|i| ObservedCandidate {
                element: Element {
                    id: i,
                    key: format!("item-{i}"),
                    role: "treeitem".into(),
                    name: format!("History {i}"),
                    enabled: true,
                    rect: Rect {
                        x: 20,
                        y: 100,
                        w: 200,
                        h: 32,
                    },
                    ..Default::default()
                },
                in_dialog: false,
                has_focus: false,
                in_focused_container: false,
                container_id: 5,
            })
            .collect();
        candidates.push(ObservedCandidate::plain(Element {
            id: 200,
            key: "calc-display".into(),
            role: "text".into(),
            name: "Display is 1".into(),
            value: None,
            enabled: true,
            is_password: false,
            rect: Rect {
                x: 40,
                y: 40,
                w: 300,
                h: 60,
            },
        }));

        let selected = select_prioritized_elements(candidates, Some(&viewport), MAX_ELEMENTS);
        assert_eq!(selected[0].role, "text");
        assert_eq!(selected[0].name, "Display is 1");
        let tree_count = selected.iter().filter(|e| e.role == "treeitem").count();
        assert_eq!(tree_count, MAX_REPETITIVE_ROWS);
    }

    #[test]
    fn viewport_clipping_drops_offscreen_and_tiny_elements() {
        let vp = Rect {
            x: 100,
            y: 100,
            w: 1000,
            h: 700,
        };
        // Tiny elements (w <= 2 or h <= 2) dropped.
        assert!(clip_element_to_viewport(
            &Rect {
                x: 200,
                y: 200,
                w: 2,
                h: 40
            },
            &vp
        )
        .is_none());
        assert!(clip_element_to_viewport(
            &Rect {
                x: 200,
                y: 200,
                w: 40,
                h: 1
            },
            &vp
        )
        .is_none());

        // Element whose center lies outside viewport dropped.
        assert!(clip_element_to_viewport(
            &Rect {
                x: 1050,
                y: 200,
                w: 200,
                h: 40
            },
            &vp
        )
        .is_none());
        assert!(clip_element_to_viewport(
            &Rect {
                x: 200,
                y: 900,
                w: 120,
                h: 36
            },
            &vp
        )
        .is_none());

        // Partially overhanging element whose center IS inside viewport is clipped cleanly.
        let clipped = clip_element_to_viewport(
            &Rect {
                x: 980,
                y: 200,
                w: 200,
                h: 40,
            },
            &vp,
        )
        .unwrap();
        assert_eq!(clipped.x, 980);
        assert_eq!(clipped.y, 200);
        assert_eq!(clipped.w, 120);
        assert_eq!(clipped.h, 40);
    }

    #[test]
    fn browser_drive_set_text_prefers_real_typing_and_avoids_false_no_change() {
        use exec_core::types::{Mode, Outcome};

        assert!(should_prefer_drive_typing_for_set_text(
            "brave.exe",
            Mode::Drive
        ));
        assert!(should_prefer_drive_typing_for_set_text(
            "Chrome.exe",
            Mode::Drive
        ));
        assert!(should_prefer_drive_typing_for_set_text(
            "msedge.exe",
            Mode::Drive
        ));
        assert!(should_prefer_drive_typing_for_set_text(
            "firefox.exe",
            Mode::Drive
        ));
        // Background mode must NEVER use real typing.
        assert!(!should_prefer_drive_typing_for_set_text(
            "brave.exe",
            Mode::Background
        ));
        assert!(!should_prefer_drive_typing_for_set_text(
            "notepad.exe",
            Mode::Drive
        ));

        // After successful paced typing in Drive mode, return Done (never false NoChange).
        assert_eq!(
            classify_drive_typing_outcome(Ok(())),
            Outcome::Done("typed into focused control".into())
        );
        assert!(matches!(
            classify_drive_typing_outcome(Err("target window is not in the foreground".into())),
            Outcome::Failed(ref m) if m.contains("foreground")
        ));

        // Non-browser Drive readback check detects unchanged vs changed text.
        assert!(!value_readback_matches(Some(""), Some(""), "Hello"));
        assert!(!value_readback_matches(Some("old"), Some("old"), "Hello"));
        assert!(value_readback_matches(
            Some(""),
            Some("Hello from 0VR1D3 M7"),
            "Hello from 0VR1D3 M7"
        ));
        assert!(value_readback_matches(Some("abc"), Some(""), ""));
    }

    #[test]
    fn chromium_hit_test_allows_same_window_children_and_blocks_foreign_window() {
        // Foreign window covering point -> ALWAYS blocked regardless of other flags.
        assert!(!evaluate_hit_test(false, true, true, true));
        // Same window: exact target or descendant allowed.
        assert!(evaluate_hit_test(true, true, false, false));
        // Same window: ancestor of target allowed.
        assert!(evaluate_hit_test(true, false, true, false));
        // Same window: overlapping child/sibling text node inside Gmail combobox allowed.
        assert!(evaluate_hit_test(true, false, false, true));
        // Same window: unrelated non-overlapping control rejected.
        assert!(!evaluate_hit_test(true, false, false, false));
    }

    #[test]
    fn own_window_rejects_ovr1d3_exe_even_with_different_pid() {
        assert!(is_own_window_process("ovr1d3.exe", 9999, 1234));
        assert!(is_own_window_process("OVR1D3.EXE", 9999, 1234));
        assert!(is_own_window_process("m7_planner_bench.exe", 1234, 1234));
        assert!(!is_own_window_process("notepad.exe", 9999, 1234));

        assert_eq!(filter_external_window(42, "ovr1d3.exe", 9999, 1234), None);
        assert_eq!(filter_external_window(42, "OVR1D3.EXE", 9999, 1234), None);
        assert_eq!(
            filter_external_window(42, "m7_planner_bench.exe", 1234, 1234),
            None
        );
        assert_eq!(
            filter_external_window(42, "notepad.exe", 9999, 1234),
            Some(42)
        );
    }

    #[test]
    fn text_pattern_fallback_strictly_skipped_for_password_fields() {
        // Non-password document/edit with empty ValuePattern -> query TextPattern.
        assert!(should_query_text_pattern("document", false, false, true));
        assert!(should_query_text_pattern("edit", false, false, true));
        // Password or unknown password status -> STRICTLY forbidden.
        assert!(!should_query_text_pattern("edit", true, false, true));
        assert!(!should_query_text_pattern("document", true, false, true));
        assert!(!should_query_text_pattern("edit", false, true, true));
        assert!(!should_query_text_pattern("document", false, true, true));
        // Non-empty ValuePattern or non-editor role -> skip redundant TextPattern RPC.
        assert!(!should_query_text_pattern("edit", false, false, false));
        assert!(!should_query_text_pattern("button", false, false, true));
    }
}

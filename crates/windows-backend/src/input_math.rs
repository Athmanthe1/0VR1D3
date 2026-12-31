//! Cross-platform pure-Rust helpers for M4–M6 execution logic.
//!
//! Covers:
//! - Virtual-desktop `SendInput` coordinate normalization and smooth path interpolation
//! - `screenshot` downscaling (<= 1280 px wide), BGRA->RGBA conversion, PNG encoding,
//!   and exact `click_point` inverse mapping across 100%/150% DPI and multi-monitor layouts
//! - `press_keys` chord parser + LIFO held-input tracking for RAII key/button release
//! - Chunked 20-char Unicode typing splitter with newline-to-`Shift+Enter` conversion
//! - Safe Start Menu app query validation and matching (never executes raw strings/args)

use exec_core::types::Rect;
use std::io::Cursor;

/// Maximum width (in pixels) for captured window screenshots.
pub const MAX_SCREENSHOT_WIDTH: u32 = 1280;
/// Maximum Unicode scalar values sent in a single `KEYEVENTF_UNICODE` typing chunk.
pub const TYPING_CHUNK_CHARS: usize = 20;
/// Delay (ms) between hardware virtual-key characters in `Drive` mode.
pub const VK_CHAR_PACING_MS: u64 = 5;
/// Conservative delay (ms) after fallback `KEYEVENTF_UNICODE` (`VK_PACKET`) characters
/// so WinUI 3 editors drain each event before the next character arrives.
pub const UNICODE_CHAR_PACING_MS: u64 = 25;
/// Delay (ms) between individual characters inside a chunk (legacy alias).
pub const CHAR_PACING_MS: u64 = 8;
/// Short settle delay (ms) after selection-clear keys (`Ctrl+A`, `BackSpace`) or `Ctrl+S`.
pub const EDIT_CLEAR_SETTLE_MS: u64 = 50;
/// Target total duration for visible virtual pointer movement.
pub const MOUSE_MOVE_DURATION_MS: u64 = 150;
/// Number of interpolation steps along a virtual pointer move path.
pub const MOUSE_MOVE_STEPS: usize = 12;
/// How long the screen fingerprint must stay unchanged to be considered settled.
pub const SETTLE_STABLE_MS: u64 = 300;
/// Maximum total time spent waiting for the screen to settle after an action.
pub const SETTLE_MAX_MS: u64 = 3_000;
/// Polling interval during post-action settle waits.
pub const SETTLE_POLL_MS: u64 = 100;
/// Maximum wait for modifier keys to be physically released before synthetic typing.
pub const MODIFIER_WAIT_MAX_MS: u64 = 3_000;

/// Metadata recorded during `screenshot` so `click_point(x, y)` maps accurately back
/// to physical virtual-desktop screen pixels across any DPI or monitor offset.
#[derive(Debug, Clone)]
pub struct CaptureMeta {
    /// Physical virtual-desktop bounds of the captured window (`GetWindowRect`).
    pub window_rect: Rect,
    /// Original captured texture width in physical pixels.
    pub orig_width: u32,
    /// Original captured texture height in physical pixels.
    pub orig_height: u32,
    /// Width of the encoded PNG sent to the planner (<= `MAX_SCREENSHOT_WIDTH`).
    pub scaled_width: u32,
    /// Height of the encoded PNG sent to the planner.
    pub scaled_height: u32,
}

impl CaptureMeta {
    /// Compute proportional downscale dimensions capped at `MAX_SCREENSHOT_WIDTH`.
    /// Never upscales smaller windows.
    pub fn from_dimensions(window_rect: Rect, orig_width: u32, orig_height: u32) -> Option<Self> {
        if orig_width == 0 || orig_height == 0 || window_rect.w <= 0 || window_rect.h <= 0 {
            return None;
        }
        let (scaled_width, scaled_height) =
            compute_scaled_dimensions(orig_width, orig_height, MAX_SCREENSHOT_WIDTH);
        Some(Self {
            window_rect,
            orig_width,
            orig_height,
            scaled_width,
            scaled_height,
        })
    }

    /// Map a pixel coordinate `(shot_x, shot_y)` in the downscaled screenshot PNG back
    /// into physical virtual-desktop screen pixels (supports negative multi-monitor offsets
    /// and 100%/150%/200% DPI scaling).
    pub fn to_screen_point(&self, shot_x: i32, shot_y: i32) -> Result<(i32, i32), String> {
        if self.scaled_width == 0
            || self.scaled_height == 0
            || self.window_rect.w <= 0
            || self.window_rect.h <= 0
        {
            return Err("invalid screenshot capture metadata".into());
        }
        if shot_x < 0
            || shot_y < 0
            || shot_x >= self.scaled_width as i32
            || shot_y >= self.scaled_height as i32
        {
            return Err(format!(
                "click_point ({shot_x}, {shot_y}) is outside screenshot bounds ({}x{})",
                self.scaled_width, self.scaled_height
            ));
        }

        // Map pixel center proportionally from screenshot space into window physical rect.
        let fx = (shot_x as f64 + 0.5) / self.scaled_width as f64;
        let fy = (shot_y as f64 + 0.5) / self.scaled_height as f64;

        let rel_x = (fx * self.window_rect.w as f64)
            .floor()
            .clamp(0.0, (self.window_rect.w - 1) as f64) as i32;
        let rel_y = (fy * self.window_rect.h as f64)
            .floor()
            .clamp(0.0, (self.window_rect.h - 1) as f64) as i32;

        Ok((
            self.window_rect.x.saturating_add(rel_x),
            self.window_rect.y.saturating_add(rel_y),
        ))
    }
}

/// Compute proportional dimensions capped at `max_width`, preserving aspect ratio and
/// guaranteeing at least `1x1`.
pub fn compute_scaled_dimensions(orig_w: u32, orig_h: u32, max_width: u32) -> (u32, u32) {
    if orig_w == 0 || orig_h == 0 {
        return (0, 0);
    }
    if orig_w <= max_width || max_width == 0 {
        return (orig_w, orig_h);
    }
    let scaled_h = ((orig_h as u64 * max_width as u64 + (orig_w as u64 / 2)) / orig_w as u64)
        .max(1)
        .min(orig_h as u64) as u32;
    (max_width, scaled_h)
}

/// Downscale a D3D11 BGRA8 staging buffer (respecting `row_pitch`) into a tightly packed
/// opaque RGBA8 buffer of size `dst_w * dst_h * 4` suitable for PNG encoding.
pub fn downscale_bgra_to_rgba(
    bgra: &[u8],
    row_pitch: usize,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("image dimensions must be non-zero".into());
    }
    let min_row_bytes = (src_w as usize)
        .checked_mul(4)
        .ok_or_else(|| "source image width overflow".to_string())?;
    if row_pitch < min_row_bytes {
        return Err("row_pitch is smaller than source row byte width".into());
    }
    let needed = row_pitch
        .checked_mul(src_h as usize - 1)
        .and_then(|v| v.checked_add(min_row_bytes))
        .ok_or_else(|| "source image buffer size overflow".to_string())?;
    if bgra.len() < needed {
        return Err("source BGRA buffer is smaller than expected".into());
    }

    let out_len = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "destination image size overflow".to_string())?;
    let mut out = vec![0u8; out_len];

    // Fast path when no scaling is required.
    if src_w == dst_w && src_h == dst_h {
        for y in 0..src_h as usize {
            let src_row = &bgra[y * row_pitch..y * row_pitch + min_row_bytes];
            let dst_row = &mut out[y * min_row_bytes..(y + 1) * min_row_bytes];
            for (s, d) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                d[0] = s[2]; // R
                d[1] = s[1]; // G
                d[2] = s[0]; // B
                d[3] = 255; // Opaque alpha
            }
        }
        return Ok(out);
    }

    // Box-averaged area downscale keeps UI text crisp compared to naive nearest-neighbor.
    for dy in 0..dst_h {
        let sy0 = (dy as u64 * src_h as u64 / dst_h as u64) as u32;
        let sy1 = (((dy + 1) as u64 * src_h as u64).div_ceil(dst_h as u64) as u32)
            .max(sy0 + 1)
            .min(src_h);
        for dx in 0..dst_w {
            let sx0 = (dx as u64 * src_w as u64 / dst_w as u64) as u32;
            let sx1 = (((dx + 1) as u64 * src_w as u64).div_ceil(dst_w as u64) as u32)
                .max(sx0 + 1)
                .min(src_w);

            let mut sum_r: u64 = 0;
            let mut sum_g: u64 = 0;
            let mut sum_b: u64 = 0;
            let mut count: u64 = 0;
            for sy in sy0..sy1 {
                let row_off = sy as usize * row_pitch;
                for sx in sx0..sx1 {
                    let off = row_off + sx as usize * 4;
                    sum_b += bgra[off] as u64;
                    sum_g += bgra[off + 1] as u64;
                    sum_r += bgra[off + 2] as u64;
                    count += 1;
                }
            }
            let dst_off = (dy as usize * dst_w as usize + dx as usize) * 4;
            out[dst_off] = (sum_r / count) as u8;
            out[dst_off + 1] = (sum_g / count) as u8;
            out[dst_off + 2] = (sum_b / count) as u8;
            out[dst_off + 3] = 255;
        }
    }

    Ok(out)
}

/// Encode a tightly packed RGBA8 buffer into PNG bytes using the pure-Rust `png` crate.
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("cannot encode empty PNG".into());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "PNG buffer size overflow".to_string())?;
    if rgba.len() != expected {
        return Err("RGBA buffer length does not match width*height*4".into());
    }

    let mut out = Vec::new();
    {
        let mut cursor = Cursor::new(&mut out);
        let mut encoder = png::Encoder::new(&mut cursor, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG header write failed: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG image write failed: {e}"))?;
    }
    Ok(out)
}

/// Generate a smooth ease-in-out cursor path from `from` to `to`.
/// Always terminates at `to` exactly.
pub fn interpolate_mouse_path(from: (i32, i32), to: (i32, i32), steps: usize) -> Vec<(i32, i32)> {
    let n = steps.max(1);
    if from == to {
        return vec![to];
    }
    let mut path = Vec::with_capacity(n);
    for i in 1..=n {
        let t = i as f64 / n as f64;
        // Smoothstep curve for natural visible pointer travel.
        let eased = t * t * (3.0 - 2.0 * t);
        let x = from.0 as f64 + (to.0 - from.0) as f64 * eased;
        let y = from.1 as f64 + (to.1 - from.1) as f64 * eased;
        path.push((x.round() as i32, y.round() as i32));
    }
    if let Some(last) = path.last_mut() {
        *last = to;
    }
    path
}

/// A single key code with Win32 extended-key metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    pub vk: u16,
    pub extended: bool,
}

/// Parsed keyboard chord (zero or more modifiers pressed before the main key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChord {
    pub modifiers: Vec<KeySpec>,
    pub key: KeySpec,
}

// Win32 virtual-key constants kept platform-independent so chord parsing tests run on Linux.
const VK_BACK_U16: u16 = 0x08;
const VK_TAB_U16: u16 = 0x09;
const VK_RETURN_U16: u16 = 0x0D;
const VK_SHIFT_U16: u16 = 0x10;
const VK_CONTROL_U16: u16 = 0x11;
const VK_MENU_U16: u16 = 0x12;
const VK_ESCAPE_U16: u16 = 0x1B;
const VK_SPACE_U16: u16 = 0x20;
const VK_PRIOR_U16: u16 = 0x21;
const VK_NEXT_U16: u16 = 0x22;
const VK_END_U16: u16 = 0x23;
const VK_HOME_U16: u16 = 0x24;
const VK_LEFT_U16: u16 = 0x25;
const VK_UP_U16: u16 = 0x26;
const VK_RIGHT_U16: u16 = 0x27;
const VK_DOWN_U16: u16 = 0x28;
const VK_INSERT_U16: u16 = 0x2D;
const VK_DELETE_U16: u16 = 0x2E;
const VK_F1_U16: u16 = 0x70;
const VK_OEM_1: u16 = 0xBA; // ;:
const VK_OEM_PLUS: u16 = 0xBB; // =+
const VK_OEM_COMMA: u16 = 0xBC; // ,<
const VK_OEM_MINUS: u16 = 0xBD; // -_
const VK_OEM_PERIOD: u16 = 0xBE; // .>
const VK_OEM_2: u16 = 0xBF; // /?
const VK_OEM_3: u16 = 0xC0; // `~
const VK_OEM_4: u16 = 0xDB; // [{
const VK_OEM_5: u16 = 0xDC; // \|
const VK_OEM_6: u16 = 0xDD; // ]}
const VK_OEM_7: u16 = 0xDE; // '"

fn parse_modifier(tok: &str) -> Option<KeySpec> {
    match tok {
        "ctrl" | "control" => Some(KeySpec {
            vk: VK_CONTROL_U16,
            extended: false,
        }),
        "shift" => Some(KeySpec {
            vk: VK_SHIFT_U16,
            extended: false,
        }),
        "alt" | "menu" => Some(KeySpec {
            vk: VK_MENU_U16,
            extended: false,
        }),
        _ => None,
    }
}

fn parse_main_key(tok: &str) -> Result<KeySpec, String> {
    let spec = match tok {
        "tab" => KeySpec {
            vk: VK_TAB_U16,
            extended: false,
        },
        "enter" | "return" => KeySpec {
            vk: VK_RETURN_U16,
            extended: false,
        },
        "esc" | "escape" => KeySpec {
            vk: VK_ESCAPE_U16,
            extended: false,
        },
        "space" => KeySpec {
            vk: VK_SPACE_U16,
            extended: false,
        },
        "backspace" | "back" => KeySpec {
            vk: VK_BACK_U16,
            extended: false,
        },
        "delete" | "del" => KeySpec {
            vk: VK_DELETE_U16,
            extended: true,
        },
        "insert" | "ins" => KeySpec {
            vk: VK_INSERT_U16,
            extended: true,
        },
        "home" => KeySpec {
            vk: VK_HOME_U16,
            extended: true,
        },
        "end" => KeySpec {
            vk: VK_END_U16,
            extended: true,
        },
        "pageup" | "pgup" => KeySpec {
            vk: VK_PRIOR_U16,
            extended: true,
        },
        "pagedown" | "pgdn" => KeySpec {
            vk: VK_NEXT_U16,
            extended: true,
        },
        "left" => KeySpec {
            vk: VK_LEFT_U16,
            extended: true,
        },
        "up" => KeySpec {
            vk: VK_UP_U16,
            extended: true,
        },
        "right" => KeySpec {
            vk: VK_RIGHT_U16,
            extended: true,
        },
        "down" => KeySpec {
            vk: VK_DOWN_U16,
            extended: true,
        },
        "-" | "minus" => KeySpec {
            vk: VK_OEM_MINUS,
            extended: false,
        },
        "=" | "equal" | "equals" | "plus" => KeySpec {
            vk: VK_OEM_PLUS,
            extended: false,
        },
        "," | "comma" => KeySpec {
            vk: VK_OEM_COMMA,
            extended: false,
        },
        "." | "period" => KeySpec {
            vk: VK_OEM_PERIOD,
            extended: false,
        },
        "/" | "slash" => KeySpec {
            vk: VK_OEM_2,
            extended: false,
        },
        ";" | "semicolon" => KeySpec {
            vk: VK_OEM_1,
            extended: false,
        },
        "'" | "quote" => KeySpec {
            vk: VK_OEM_7,
            extended: false,
        },
        "[" | "lbracket" => KeySpec {
            vk: VK_OEM_4,
            extended: false,
        },
        "]" | "rbracket" => KeySpec {
            vk: VK_OEM_6,
            extended: false,
        },
        "\\" | "backslash" => KeySpec {
            vk: VK_OEM_5,
            extended: false,
        },
        "`" | "backtick" | "grave" => KeySpec {
            vk: VK_OEM_3,
            extended: false,
        },
        s if s.starts_with('f') && s.len() <= 3 => {
            let n: u16 = s[1..]
                .parse()
                .map_err(|_| format!("unknown key token: {tok:?}"))?;
            if !(1..=12).contains(&n) {
                return Err(format!("unsupported function key: {tok:?}"));
            }
            KeySpec {
                vk: VK_F1_U16 + (n - 1),
                extended: false,
            }
        }
        s if s.len() == 1 => {
            let ch = s.as_bytes()[0];
            if ch.is_ascii_lowercase() {
                KeySpec {
                    vk: ch.to_ascii_uppercase() as u16,
                    extended: false,
                }
            } else if ch.is_ascii_digit() {
                KeySpec {
                    vk: ch as u16,
                    extended: false,
                }
            } else {
                return Err(format!("unknown key token: {tok:?}"));
            }
        }
        _ => return Err(format!("unknown key token: {tok:?}")),
    };
    Ok(spec)
}

/// Parse a chord string like `"ctrl+s"`, `"shift+tab"`, `"enter"`, or `"ctrl+shift+p"`.
/// Explicitly rejects Windows-key shortcuts as defense-in-depth behind `exec_core::policy`.
pub fn parse_key_chord(keys: &str) -> Result<ParsedChord, String> {
    let cleaned = keys.trim().to_ascii_lowercase().replace(' ', "");
    if cleaned.is_empty() {
        return Err("empty key chord".into());
    }
    let parts: Vec<&str> = cleaned.split('+').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("malformed key chord: {keys:?}"));
    }

    let mut modifiers = Vec::new();
    for (idx, part) in parts.iter().enumerate() {
        if matches!(
            *part,
            "win" | "windows" | "super" | "meta" | "lwin" | "rwin"
        ) {
            return Err("Windows key shortcuts are blocked".into());
        }
        let is_last = idx + 1 == parts.len();
        if !is_last {
            let Some(mod_key) = parse_modifier(part) else {
                return Err(format!("unknown modifier key: {part:?}"));
            };
            if !modifiers.contains(&mod_key) {
                modifiers.push(mod_key);
            }
        } else {
            if parse_modifier(part).is_some() {
                return Err(format!("modifier-only chord is not supported: {keys:?}"));
            }
            let key = parse_main_key(part)?;
            return Ok(ParsedChord { modifiers, key });
        }
    }
    Err(format!("malformed key chord: {keys:?}"))
}

/// Mouse button tracked by [`HeldInputTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

/// Pure-Rust tracker backing the Win32 RAII `Drop` guard so every held key and mouse
/// button is guaranteed to be released in LIFO order on stop, pause, error, or panic.
#[derive(Debug, Default)]
pub struct HeldInputTracker {
    keys: Vec<KeySpec>,
    buttons: Vec<MouseButton>,
}

impl HeldInputTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_key_down(&mut self, spec: KeySpec) {
        if !self.keys.contains(&spec) {
            self.keys.push(spec);
        }
    }

    pub fn record_key_up(&mut self, spec: KeySpec) {
        self.keys.retain(|&k| k != spec);
    }

    pub fn record_button_down(&mut self, btn: MouseButton) {
        if !self.buttons.contains(&btn) {
            self.buttons.push(btn);
        }
    }

    pub fn record_button_up(&mut self, btn: MouseButton) {
        self.buttons.retain(|&b| b != btn);
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }

    pub fn held_keys(&self) -> &[KeySpec] {
        &self.keys
    }

    pub fn held_buttons(&self) -> &[MouseButton] {
        &self.buttons
    }

    /// Drain all currently held inputs in reverse (LIFO) press order.
    pub fn drain_release_order(&mut self) -> (Vec<MouseButton>, Vec<KeySpec>) {
        let mut buttons = std::mem::take(&mut self.buttons);
        let mut keys = std::mem::take(&mut self.keys);
        buttons.reverse();
        keys.reverse();
        (buttons, keys)
    }
}

/// One segment emitted by [`split_typing_chunks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextSegment {
    /// Up to `max_chars` Unicode characters typed via `KEYEVENTF_UNICODE`.
    Text(String),
    /// A line break converted into `Shift+Enter` so chat/mail inputs don't accidentally send.
    ShiftEnter,
}

/// Split `text` into chunks of at most `max_chars` Unicode scalar values, converting
/// `\r\n`, `\n`, and `\r` into `TextSegment::ShiftEnter`.
pub fn split_typing_chunks(text: &str, max_chars: usize) -> Vec<TextSegment> {
    let cap = max_chars.max(1);
    let mut segments = Vec::new();
    let mut buf = String::new();
    let mut buf_chars = 0usize;
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\r' || ch == '\n' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if !buf.is_empty() {
                segments.push(TextSegment::Text(std::mem::take(&mut buf)));
                buf_chars = 0;
            }
            segments.push(TextSegment::ShiftEnter);
            continue;
        }
        buf.push(ch);
        buf_chars += 1;
        if buf_chars >= cap {
            segments.push(TextSegment::Text(std::mem::take(&mut buf)));
            buf_chars = 0;
        }
    }

    if !buf.is_empty() {
        segments.push(TextSegment::Text(buf));
    }
    segments
}

/// Return true when a Win32 window class name represents a native `Edit` or `RichEdit*`
/// control whose text can be updated safely via `WM_SETTEXT` without stealing focus.
pub fn is_win32_edit_class(class_name: &str) -> bool {
    let lower = class_name.trim().to_ascii_lowercase();
    lower == "edit" || lower.starts_with("richedit")
}

/// Strategy chosen for typing a single character in `Drive` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharInputPlan {
    /// Printable ASCII mapped via `VkKeyScanExW` requiring only none (`0`) or `Shift` (`1`).
    VirtualKey { vk: u16, shift: bool },
    /// Fallback to `KEYEVENTF_UNICODE` (`VK_PACKET`) for non-ASCII or non-Shift chords.
    Unicode,
}

/// Classify a character using the return value of `VkKeyScanExW`.
/// Only uses hardware VK events for printable ASCII (`0x20..=0x7E`) when `VkKeyScanExW`
/// succeeds (`!= -1`) and requires strictly no modifiers (`0`) or `Shift` (`1`) — never `Ctrl`/`Alt`.
pub fn classify_char_input(ch: char, vk_scan_result: Option<i16>) -> CharInputPlan {
    if !matches!(ch as u32, 0x20..=0x7E) {
        return CharInputPlan::Unicode;
    }
    let Some(scan) = vk_scan_result else {
        return CharInputPlan::Unicode;
    };
    if scan == -1 {
        return CharInputPlan::Unicode;
    }
    let vk = (scan & 0xFF) as u16;
    let shift_state = ((scan >> 8) & 0xFF) as u8;
    if vk == 0 {
        return CharInputPlan::Unicode;
    }
    match shift_state {
        0 => CharInputPlan::VirtualKey { vk, shift: false },
        1 => CharInputPlan::VirtualKey { vk, shift: true },
        _ => CharInputPlan::Unicode,
    }
}

/// Group a text chunk into per-character UTF-16 code-unit sequences so BMP characters
/// are sent one down+up pair at a time and astral characters (surrogate pairs) stay intact.
pub fn utf16_char_units(chunk: &str) -> Vec<Vec<u16>> {
    let mut out = Vec::with_capacity(chunk.chars().count());
    let mut tmp = [0u16; 2];
    for ch in chunk.chars() {
        let encoded = ch.encode_utf16(&mut tmp);
        out.push(encoded.to_vec());
    }
    out
}

/// Safe launch target discovered from the Windows Start Menu or AppsFolder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartMenuTarget {
    /// Full path to a discovered `.lnk` shortcut (launched with zero arguments).
    ShortcutPath(String),
    /// AppUserModelID discovered from `FOLDERID_AppsFolder` (launched via `shell:AppsFolder\`).
    AppUserModelId(String),
}

/// Discovered Start Menu application entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartMenuApp {
    pub name: String,
    pub target: StartMenuTarget,
}

const BLOCKED_APP_TOKENS: &[&str] = &[
    "powershell",
    "cmd",
    "command prompt",
    "terminal",
    "regedit",
    "registry editor",
    "windows subsystem",
    "wsl",
    "git bash",
];

/// Validate that an `open_app` query is a plain app name — never a path, argument list,
/// shell metacharacter string, or blocked shell name.
pub fn is_safe_app_query(query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return false;
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\\' | '/'
                    | ':'
                    | ';'
                    | '&'
                    | '|'
                    | '`'
                    | '$'
                    | '<'
                    | '>'
                    | '"'
                    | '\''
                    | '('
                    | ')'
                    | '{'
                    | '}'
            )
    }) {
        return false;
    }
    // Reject obvious CLI flag invocations like "notepad -flag".
    if trimmed.contains(" -") || trimmed.starts_with('-') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".exe")
        || lower.ends_with(".bat")
        || lower.ends_with(".cmd")
        || lower.ends_with(".ps1")
        || lower.ends_with(".vbs")
        || lower.ends_with(".msi")
    {
        return false;
    }
    !BLOCKED_APP_TOKENS.iter().any(|b| lower.contains(b))
}

fn is_safe_start_menu_entry(app: &StartMenuApp) -> bool {
    let lower = app.name.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.contains("uninstall") {
        return false;
    }
    !BLOCKED_APP_TOKENS.iter().any(|b| lower.contains(b))
}

/// Safely match an `open_app` name against discovered Start Menu applications.
/// Priority: exact case-insensitive match → prefix match → substring match.
pub fn match_start_menu_app<'a>(
    query: &str,
    apps: &'a [StartMenuApp],
) -> Result<&'a StartMenuApp, String> {
    if !is_safe_app_query(query) {
        return Err(format!(
            "refused unsafe or blocked app query: {:?}",
            query.trim()
        ));
    }
    let needle = query.trim().to_ascii_lowercase();

    let eligible: Vec<&StartMenuApp> = apps
        .iter()
        .filter(|a| is_safe_start_menu_entry(a))
        .collect();

    if let Some(exact) = eligible
        .iter()
        .copied()
        .find(|a| a.name.trim().to_ascii_lowercase() == needle)
    {
        return Ok(exact);
    }
    if let Some(prefix) = eligible
        .iter()
        .copied()
        .find(|a| a.name.trim().to_ascii_lowercase().starts_with(&needle))
    {
        return Ok(prefix);
    }
    if let Some(substr) = eligible
        .iter()
        .copied()
        .find(|a| a.name.trim().to_ascii_lowercase().contains(&needle))
    {
        return Ok(substr);
    }
    Err(format!(
        "no matching Start Menu app found for {:?}",
        query.trim()
    ))
}

/// Validate an `AppUserModelID` before composing `shell:AppsFolder\<AUMID>`.
pub fn is_safe_aumid(aumid: &str) -> bool {
    !aumid.is_empty()
        && aumid.len() <= 260
        && !aumid.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | ';' | '&' | '|' | '`' | '$' | '<' | '>' | '/' | '\\'
                )
        })
}

/// Validate an `http://` or `https://` URL before passing to `ShellExecuteW`.
pub fn is_safe_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::VirtualDesktop;

    #[test]
    fn screenshot_downscale_and_click_point_inverse_100_and_150_dpi() {
        // 100% DPI 1920x1080 window on primary monitor -> scaled to 1280x720.
        let win_100 = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let meta_100 = CaptureMeta::from_dimensions(win_100, 1920, 1080).unwrap();
        assert_eq!(meta_100.scaled_width, 1280);
        assert_eq!(meta_100.scaled_height, 720);
        assert_eq!(meta_100.to_screen_point(0, 0).unwrap(), (0, 0));
        assert_eq!(meta_100.to_screen_point(640, 360).unwrap(), (960, 540));
        assert!(meta_100.to_screen_point(1280, 0).is_err());
        assert!(meta_100.to_screen_point(-1, 10).is_err());

        // 150% DPI window positioned on a left secondary monitor (negative X offset).
        let win_150 = Rect {
            x: -2400,
            y: 120,
            w: 2400,
            h: 1350,
        };
        let meta_150 = CaptureMeta::from_dimensions(win_150, 2400, 1350).unwrap();
        assert_eq!(meta_150.scaled_width, 1280);
        assert_eq!(meta_150.scaled_height, 720);
        let (sx, sy) = meta_150.to_screen_point(640, 360).unwrap();
        assert!((sx - (-1200)).abs() <= 2, "sx={sx}");
        assert!((sy - 795).abs() <= 2, "sy={sy}");

        // Verify normalized SendInput coordinate stays in 0..=65535 for negative monitor.
        let dual = VirtualDesktop {
            left: -2560,
            top: 0,
            width: 5120,
            height: 1440,
        };
        let (nx, ny) = dual.normalize_point(sx, sy);
        assert!((0..=65_535).contains(&nx));
        assert!((0..=65_535).contains(&ny));

        // Smaller windows are never upscaled.
        let small = CaptureMeta::from_dimensions(
            Rect {
                x: 100,
                y: 200,
                w: 800,
                h: 600,
            },
            800,
            600,
        )
        .unwrap();
        assert_eq!((small.scaled_width, small.scaled_height), (800, 600));
        assert_eq!(small.to_screen_point(400, 300).unwrap(), (500, 500));
    }

    #[test]
    fn bgra_downscale_and_png_encoding_produce_valid_png() {
        // 4x2 BGRA image with row_pitch padding (24 bytes instead of 16).
        let mut buf = vec![0xAAu8; 24 * 2];
        // Pixel (0,0) pure red in BGRA = (0, 0, 255, 128)
        buf[0..4].copy_from_slice(&[0, 0, 255, 128]);
        // Pixel (1,0) pure green in BGRA = (0, 255, 0, 255)
        buf[4..8].copy_from_slice(&[0, 255, 0, 255]);
        // Pixel (2,0) pure blue in BGRA = (255, 0, 0, 255)
        buf[8..12].copy_from_slice(&[255, 0, 0, 255]);
        // Pixel (3,0) white
        buf[12..16].copy_from_slice(&[255, 255, 255, 255]);

        let rgba = downscale_bgra_to_rgba(&buf, 24, 4, 2, 4, 2).unwrap();
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&rgba[8..12], &[0, 0, 255, 255]);

        let png_bytes = encode_rgba_png(&rgba, 4, 2).unwrap();
        assert!(png_bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));

        let scaled = downscale_bgra_to_rgba(&buf, 24, 4, 2, 2, 1).unwrap();
        assert_eq!(scaled.len(), 2 * 4);
        assert_eq!(scaled[3], 255);
    }

    #[test]
    fn mouse_path_interpolates_smoothly_and_lands_exactly() {
        let path = interpolate_mouse_path((-100, 50), (500, 350), MOUSE_MOVE_STEPS);
        assert_eq!(path.len(), MOUSE_MOVE_STEPS);
        assert_eq!(*path.last().unwrap(), (500, 350));
        assert!(path[0].0 > -100 && path[0].0 < 500);
        // Same point returns single entry.
        assert_eq!(
            interpolate_mouse_path((10, 20), (10, 20), 12),
            vec![(10, 20)]
        );
    }

    #[test]
    fn key_chord_parser_and_held_input_tracker_lifo_release() {
        let ctrl_s = parse_key_chord("ctrl+s").unwrap();
        assert_eq!(
            ctrl_s.modifiers,
            vec![KeySpec {
                vk: VK_CONTROL_U16,
                extended: false
            }]
        );
        assert_eq!(
            ctrl_s.key,
            KeySpec {
                vk: b'S' as u16,
                extended: false
            }
        );

        let shift_tab = parse_key_chord("Shift + Tab").unwrap();
        assert_eq!(shift_tab.modifiers[0].vk, VK_SHIFT_U16);
        assert_eq!(shift_tab.key.vk, VK_TAB_U16);

        let down = parse_key_chord("down").unwrap();
        assert!(down.key.extended);
        assert_eq!(down.key.vk, VK_DOWN_U16);

        let f5 = parse_key_chord("f5").unwrap();
        assert_eq!(f5.key.vk, VK_F1_U16 + 4);

        // Windows key shortcuts & malformed chords rejected.
        assert!(parse_key_chord("win+r").is_err());
        assert!(parse_key_chord("ctrl+").is_err());
        assert!(parse_key_chord("ctrl").is_err());
        assert!(parse_key_chord("boguskey").is_err());

        // HeldInputTracker releases buttons and keys in LIFO order.
        let mut tracker = HeldInputTracker::new();
        tracker.record_key_down(KeySpec {
            vk: VK_CONTROL_U16,
            extended: false,
        });
        tracker.record_key_down(KeySpec {
            vk: b'S' as u16,
            extended: false,
        });
        tracker.record_button_down(MouseButton::Left);
        tracker.record_button_down(MouseButton::Right);

        let (btns, keys) = tracker.drain_release_order();
        assert_eq!(btns, vec![MouseButton::Right, MouseButton::Left]);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].vk, b'S' as u16);
        assert_eq!(keys[1].vk, VK_CONTROL_U16);
        assert!(tracker.is_empty());
    }

    #[test]
    fn chunked_typing_splits_at_20_chars_and_converts_newlines() {
        let text = "12345678901234567890abc\r\nline2\nline3";
        let segs = split_typing_chunks(text, TYPING_CHUNK_CHARS);
        assert_eq!(
            segs,
            vec![
                TextSegment::Text("12345678901234567890".into()),
                TextSegment::Text("abc".into()),
                TextSegment::ShiftEnter,
                TextSegment::Text("line2".into()),
                TextSegment::ShiftEnter,
                TextSegment::Text("line3".into()),
            ]
        );

        // Multi-byte UTF-8 counts scalar values, never corrupting UTF-8.
        let emoji = "é".repeat(25);
        let segs_utf8 = split_typing_chunks(&emoji, TYPING_CHUNK_CHARS);
        assert_eq!(segs_utf8.len(), 2);
        assert_eq!(segs_utf8[0], TextSegment::Text("é".repeat(20)));
        assert_eq!(segs_utf8[1], TextSegment::Text("é".repeat(5)));

        // Per-character UTF-16 grouping keeps surrogate pairs together.
        let units = utf16_char_units("a😀é");
        assert_eq!(units.len(), 3);
        assert_eq!(units[0].len(), 1);
        assert_eq!(units[1].len(), 2); // surrogate pair for 😀
        assert_eq!(units[2].len(), 1);
        assert_eq!(VK_CHAR_PACING_MS, 5);
        assert_eq!(UNICODE_CHAR_PACING_MS, 25);
        assert_eq!(EDIT_CLEAR_SETTLE_MS, 50);
    }

    #[test]
    fn ascii_vk_vs_unicode_classification_and_shift_raii_tracking() {
        // Plain lowercase ASCII 'n' (shift=0, vk=0x4E) -> hardware VK without Shift.
        assert_eq!(
            classify_char_input('n', Some(0x004E)),
            CharInputPlan::VirtualKey {
                vk: 0x4E,
                shift: false
            }
        );
        // Uppercase/shifted ASCII 'A' (shift=1, vk=0x41) -> hardware VK with Shift.
        assert_eq!(
            classify_char_input('A', Some(0x0141)),
            CharInputPlan::VirtualKey {
                vk: 0x41,
                shift: true
            }
        );
        // Ctrl/Alt/AltGr shift bits (>= 2) -> never synthesize modifier chords; fall back to Unicode.
        assert_eq!(
            classify_char_input('@', Some(0x0632)),
            CharInputPlan::Unicode
        );
        assert_eq!(
            classify_char_input('e', Some(0x0245)),
            CharInputPlan::Unicode
        );
        // Unmappable (-1) or non-ASCII -> Unicode fallback.
        assert_eq!(classify_char_input('a', Some(-1)), CharInputPlan::Unicode);
        assert_eq!(
            classify_char_input('é', Some(0x0045)),
            CharInputPlan::Unicode
        );
        assert_eq!(classify_char_input('—', None), CharInputPlan::Unicode);

        // Win32 Edit class matcher.
        assert!(is_win32_edit_class("Edit"));
        assert!(is_win32_edit_class("EDIT"));
        assert!(is_win32_edit_class("RichEdit50W"));
        assert!(is_win32_edit_class("RichEditD2DPT"));
        assert!(!is_win32_edit_class("TextBox"));
        assert!(!is_win32_edit_class("Button"));

        // Verify RAII tracker releases target key before VK_SHIFT (LIFO).
        let mut tracker = HeldInputTracker::new();
        let shift = KeySpec {
            vk: VK_SHIFT_U16,
            extended: false,
        };
        let key_a = KeySpec {
            vk: 0x41,
            extended: false,
        };
        tracker.record_key_down(shift);
        tracker.record_key_down(key_a);
        let (_, keys) = tracker.drain_release_order();
        assert_eq!(keys, vec![key_a, shift]);
    }

    #[test]
    fn start_menu_matcher_rejects_raw_shells_and_arguments() {
        let apps = vec![
            StartMenuApp {
                name: "Notepad".into(),
                target: StartMenuTarget::AppUserModelId(
                    "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".into(),
                ),
            },
            StartMenuApp {
                name: "Paint".into(),
                target: StartMenuTarget::AppUserModelId("Microsoft.Paint_8wekyb3d8bbwe!App".into()),
            },
            StartMenuApp {
                name: "Windows PowerShell".into(),
                target: StartMenuTarget::ShortcutPath(r"C:\PowerShell.lnk".into()),
            },
            StartMenuApp {
                name: "Notepad++".into(),
                target: StartMenuTarget::ShortcutPath(
                    r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Notepad++.lnk".into(),
                ),
            },
        ];

        // Exact match wins over prefix match ("Notepad" vs "Notepad++").
        assert_eq!(
            match_start_menu_app("notepad", &apps).unwrap().name,
            "Notepad"
        );
        assert_eq!(match_start_menu_app("pai", &apps).unwrap().name, "Paint");

        // Reject shell strings, paths, flags, and blocked executables.
        for bad in [
            "cmd.exe",
            "cmd /c whoami",
            "powershell",
            "Windows PowerShell",
            r"C:\Windows\System32\calc.exe",
            "notepad foo & calc",
            "notepad -safe",
            "https://example.com",
            "",
        ] {
            assert!(
                match_start_menu_app(bad, &apps).is_err(),
                "expected rejection for {bad:?}"
            );
        }

        assert!(is_safe_http_url("https://example.com/path"));
        assert!(is_safe_http_url("http://localhost:8080"));
        assert!(!is_safe_http_url("file:///C:/Windows/cmd.exe"));
        assert!(!is_safe_http_url("javascript:alert(1)"));
        assert!(!is_safe_http_url("https://example.com/\nfoo"));
        assert!(is_safe_aumid("Microsoft.Paint_8wekyb3d8bbwe!App"));
        assert!(!is_safe_aumid("bad;cmd"));
    }
}

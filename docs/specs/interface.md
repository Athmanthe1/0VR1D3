# 0VR1D3 Interface & Visual Specification

## 1. Design Tokens
* **Aesthetic:** Calm matte graphite desktop HUD (Raycast / Linear / Wispr Flow restraint). Zero neon, zero WebGL, zero glassmorphism clutter.
* **Single Accent:** `#FF7A45` (Burnt Orange-Amber). States vary brightness/opacity (`35%` -> `100%`), never hue.
* **Typography:** `Inter` (12px–14px UI) and `JetBrains Mono` (11px–12px shortcuts, model IDs, logs).

| Token | Value | Usage |
| :--- | :--- | :--- |
| `--bg-canvas` | `#0F0F11` | Window canvas (Command Bar, Settings) |
| `--bg-surface` | `#161619` | Cards, inputs, inset panels |
| `--bg-hover` | `#1F1F23` | Interactive hover/active rows |
| `--border-hairline` | `rgba(255, 255, 255, 0.08)` | 1px borders on all surfaces |
| `--text-primary` | `#F4F4F5` | Primary labels, action descriptions |
| `--text-secondary` | `#A1A1AA` | Target app/window titles, hints |
| `--text-muted` | `#52525B` | Keycap badges, inactive labels |
| `--accent-primary` | `#FF7A45` | Active Drive state, orb core/halo, countdown bar |
| `--danger-matte` | `#E11D48` | High-risk badge in Approval Card only |

---

## 2. Window Topology (4 WebView Windows + 1 Native Rust Overlay)
To stay under the **150 MB idle RAM** target, only `OrbWindow` stays alive at idle; all other WebView windows are created on demand and closed when dismissed. All 0VR1D3 windows set `WDA_EXCLUDEFROMCAPTURE`.

1. **`OrbWindow` (Always Alive):** Frameless, transparent, always-on-top, `skipTaskbar: true`, draggable (`180px × 140px`). Anchored bottom-center or bottom-right.
2. **`CommandBarWindow` (Lazy):** Frameless, `580px` wide, centered upper-third of active monitor. Opened via clicking the orb or hotkey tap.
3. **`ApprovalCardWindow` (Lazy):** Frameless, `420px` wide, always-on-top, never click-through. Spawned only on `Verdict::Ask`.
4. **`SettingsWindow` (Lazy):** Standard native window, `760px × 580px`. Opened from tray menu or orb gear icon.
5. **`GuideOverlay` (Native Win32 Layered Window — No WebView):** Drawn in `crates/windows-backend` (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE`) for pixel-exact DPI scaling across monitors.

---

## 3. Component 1: Floating Voice Orb (`VoiceOrb`)
Built with **SVG + CSS + `motion`** (zero WebGL / Three.js).
* **Geometry:** `64px` matte dark sphere (`#161619` fill, `1px` crisp hairline rim, soft radial inner core in `#FF7A45`). Subtle cursor tilt (`max 10deg`) on hover.
* **Compact Pill Below Orb:** Mode eyebrow (`DRY RUN` / `GUIDE` / `BG` / `DRIVE`) + 1-line status caption + tiny `"left today"` quota counter when active.
* **4 Visual States:**
  1. **`idle` (35% accent):** Calm 4s breathing scale (`0.98` -> `1.02`). Caption: `"Hold Ctrl+Alt+Space"`.
  2. **`listening` (100% accent):** Tightened core + concentric ring scaled by live mic RMS amplitude. Caption: live transcript / `"Listening..."`.
  3. **`thinking` (65% accent):** Rotating conic arc along the 1px rim. Caption: current action/step summary.
  4. **`speaking` (85% accent):** Subtle pulsing ring synced to TTS playback. Caption: spoken line.

---

## 4. Component 2: Command Bar (`CommandBarWindow`)
Single-row matte bar (`#0F0F11`, `1px solid rgba(255,255,255,0.10)`, `rounded-xl`):
* **Left:** 12px status dot (`#FF7A45` solid in `Drive`, muted ring otherwise).
* **Center:** Borderless 14px input (`"Tell 0VR1D3 what to do..."`).
* **Right:**
  * Compact 4-mode segmented selector: `Dry` | `Guide` | `Bg` | `Drive` (`Drive` uses `rgba(255,122,69,0.15)` fill + `#FF7A45` text).
  * Stop hint badge: `Esc ×2`.
* **Execution Sub-Drawer (shown only while running):** 3-line compact feed (previous step `✓`, active step `●`, and physical **`Stop`** button).

---

## 5. Component 3: Approval Card (`ApprovalCardWindow`)
Shown on `Verdict::Ask` (`420px` width, `#161619`, `1px solid rgba(255,122,69,0.45)`):
1. **Top 60s Countdown Bar:** `3px` `#FF7A45` bar shrinking linearly over 60 seconds; auto-declines at `0s`.
2. **Header:** Warning icon + `"Approval Required"` + `HIGH RISK` pill (`#E11D48`).
3. **Details Inset (`#0F0F11`, `rounded-lg`, `p-3`):**
   * **Action:** Plain-English `exec_core::engine::describe()` string.
   * **Target:** Process name + window title.
   * **Reason:** Exact `Verdict::Ask` string from Rust.
4. **Footer (Physical Click to Approve; `Esc` to Cancel; Enter/Space Disabled):**
   * **`Cancel (Esc)`** (`bg-zinc-900 text-zinc-300 border-zinc-800`)
   * **`Approve Action`** (`bg-[#FF7A45] text-zinc-950 font-semibold`, never auto-focused)

---

## 6. Component 4: Native Guide Overlay (`GuideOverlay`)
* `2px solid #FF7A45` crisp box around exact physical UIA `Rect` bounds with light `rgba(255,122,69,0.08)` tint.
* Top-left attached matte label (`#161619` fill, `1px solid #FF7A45` border, `#F4F4F5` text, e.g. `"1. Click Save"`).
* Strictly click-through and excluded from screen capture.

---

## 7. Component 5: Single-Screen Settings (`SettingsWindow`)
One scrollable page (`max-w-2xl mx-auto p-6 space-y-6`) with 4 hairline-bordered sections:
1. **First-Run / Providers:** Provider selector (`Gemini`, `Groq`, `NVIDIA NIM`, `OpenRouter`), masked API key input (saved to Windows Credential Manager), `Refresh Models` + `Test Key` buttons, and separate pickers for Planner, Vision, and Speech models. Privacy notice: *"Screen content outside blocked apps is sent to your chosen provider."*
2. **Voice & Hotkeys:** Microphone picker, Windows TTS voice/toggle, rebindable hold-to-talk hotkey (default `Ctrl+Alt+Space` with conflict warning) and rebindable Stop key.
3. **Safety & Blocked Apps:** Read-only locked guardrails summary (`Esc ×2` kill switch, physical-only approval, password/admin/shell blocks), editable blocked apps & window-title keywords list, and `"Ask before every click"` switch for mail/chat/banking apps.
4. **Recipes & History:** Saved zero-AI UIA recipes (`Run`, `Delete`) and local on-disk task history viewer (`Clear`).
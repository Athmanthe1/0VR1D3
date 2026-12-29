---
trigger: glob
globs: "**/*.rs, **/Cargo.toml"
description: "Rust, Win32 UI Automation, SendInput, hooks, WGC, and exec-core safety invariants."
---

# Rust & Windows Backend Rules

## 1. Crate Boundaries
- `crates/exec-core` MUST remain 100% platform-agnostic (zero `windows` or `tauri` dependencies) so its tests run fast anywhere.
- Any modification to `crates/exec-core/src/policy.rs` MUST include a new unit test in `tests.rs` proving the rule.
- Add dependencies via `cargo add` so latest compatible versions are locked cleanly; inspect crate docs before calling Win32 bindings.

## 2. Win32 Threading, DPI & Timeouts (`crates/windows-backend`)
- Process must be **Per-Monitor DPI Aware V2**. All `Rect` coordinates are physical virtual-desktop pixels (`i32`, may be negative on multi-monitor layouts).
- Run all UI Automation calls on a dedicated **COM MTA** worker thread—never on the Tauri UI thread.
- Enforce a **3-second timeout** per UIA call. On timeout, return `Outcome::Unknown`, abandon the wedged worker thread, and spawn a fresh one. Never auto-retry a timed-out action.
- Run `engine::run` on its own background thread.

## 3. Input, Hooks & Safety Guarantees
- Mouse movement via `SendInput` uses `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` normalized over `SM_XVIRTUALSCREEN`, `SM_YVIRTUALSCREEN`, `SM_CXVIRTUALSCREEN`, `SM_CYVIRTUALSCREEN` (`nx = (x - vx) * 65535 / (vw - 1)`).
- Always attach an RAII `Drop` guard around key/button presses so every held modifier or mouse button is released on panic, cancel, or pause.
- Low-level keyboard (`WH_KEYBOARD_LL`) and mouse (`WH_MOUSE_LL`) hooks run on a dedicated message-pump thread. Callbacks ONLY inspect `LLKHF_INJECTED` / `LLMHF_INJECTED` + `dwExtraInfo` and flip atomics—never block or allocate inside hook callbacks.
- Tag all synthetic inputs from 0VR1D3 in `dwExtraInfo`. Physical `Esc` twice within 500 ms sets `cancel`; any other physical input during `Drive` pauses execution.
- Before clicking, verify target window is foreground and hit-test the target coordinate; if covered, return `Outcome::Failed("covered")`.
- Hide all 0VR1D3 windows from capture using `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)`.
- Render `Guide` mode highlights via a native Win32 click-through layered window (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE`) excluded from capture.

## 4. Secrets & Shell Hygiene
- Read/write provider API keys exclusively via Windows Credential Manager (`CredWriteW`, `CredReadW`, `CredDeleteW`) under target prefix `0VR1D3/`. Zeroize secret buffers when dropped.
- `open_app` resolves only installed Start Menu apps/AppUserModelIDs—never pass raw user/LLM strings to `cmd`, `powershell`, or `CreateProcess` with arguments.
- Never hard-code LLM model IDs in `crates/planner`; fetch live models from provider APIs and validate before saving.
- Invoke the `rust-review` skill before closing Step 5 and Step 9.
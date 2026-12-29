---
trigger: glob
globs: "src/**/*.ts, src/**/*.tsx, src/**/*.css, src-tauri/tauri.conf.json"
description: "0VR1D3 matte graphite UI rules, design tokens, window lifecycle, and React/Tailwind constraints."
---

# Frontend & Tauri UI Rules

Invoke the `frontend-design` skill before building or updating components. Strictly follow `docs/specs/interface.md`.

## 1. Visual Lock
- **Theme:** Calm matte graphite (`#0F0F11` canvas, `#161619` surface, `#1F1F23` hover, `rgba(255,255,255,0.08)` 1px hairline borders).
- **Single Accent Color:** `#FF7A45` (burnt orange-amber). Vary opacity/intensity (`35%` to `100%`) by state; never introduce a second brand hue. Use `#E11D48` strictly for high-risk warning badges.
- **Fonts:** `Inter` (UI) and `JetBrains Mono` (shortcuts, model IDs, coordinates).
- **Forbidden:** Neon glows, rainbow/mesh gradients, glassmorphism blur clutter, Three.js/WebGL canvases, multi-tab settings mazes, extra popups.

## 2. Performance & Window Lifecycle
- Only `OrbWindow` stays alive when idle.
- `CommandBarWindow`, `ApprovalCardWindow`, and `SettingsWindow` MUST be lazily created or cleanly hidden/destroyed to keep idle RAM under `150 MB`.
- `GuideOverlay` is rendered natively in Rust (Win32 layered window), NOT as a WebView2 window.
- Build the floating orb (`VoiceOrb`) with **SVG + CSS + `motion`** (no Three.js / `@react-three/fiber`).

## 3. Security & IPC Boundaries
- Frontend is strictly a view + command dispatcher over Tauri `invoke` and event listeners.
- Never store API keys in `localStorage`, `sessionStorage`, or frontend state beyond immediate submission to Rust.
- `ApprovalCardWindow` MUST disable `Enter`/`Space` submission on the Approve button (`onKeyDown` guard + no auto-focus on Approve); only physical mouse click sends approval, and `Esc` sends cancel. Rust independently verifies physical input.
- Display all 4 real modes (`DryRun`, `Guide`, `Background`, `Drive`) matching `exec-core::types::Mode` verbatim—never invent mismatched aliases.
- Lock dependencies via `package-lock.json` (`npm ci`); never use `--legacy-peer-deps`.
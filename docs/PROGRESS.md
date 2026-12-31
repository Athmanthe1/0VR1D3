# 0VR1D3 Progress Log

## Step 1 — Repo Cleanup, Toolchain, Skills, Workspace Scaffold & Windows CI
**Status:** PASS (Linux host and GitHub Actions CI green).

### Completed
- **Phase 0 (Repo path cleanup):**
  - Deleted empty `.agents/rules/workflow-and-testing.md`.
  - Renamed `.agents/rules/workflow_testing_rules_linux_host_windows_target.md` → `.agents/rules/workflow-and-testing.md` (verified `trigger: always_on` frontmatter).
  - Renamed `docs/progress.md` → `docs/PROGRESS.md`.
  - Renamed `docs/specs/execution_spec.md` → `docs/specs/execution.md`.
- **Phase 1 (Toolchain & Authorized Skills):**
  - `git`: `2.56.1`
  - `node`: `v22.23.4`
  - `npm`: `10.9.9`
  - `agy`: `1.6.5`
  - Rust installed via `rustup` (`~/.cargo/bin`, `~/.rustup`):
    - `rustup`: `1.29.4 (373310ae7 2026-12-15)`
    - `rustc`: `1.101.0 (4fe83d837 2026-12-22)`
    - `cargo`: `1.101.0 (6b5fa4792 2026-12-16)`
    - `rustfmt`: `1.12.0-stable (4fe83d837d 2026-12-22)`
    - `clippy`: `0.1.101 (4fe83d837d 2026-12-22)`
  - `cargo-audit`: `0.23.0` (`cargo install cargo-audit --locked`)
  - **4 Authorized tools/skills installed (no extras):**
    1. `rtk`: `v1.4.0` (`github.com/rtk-ai/rtk`, release commit `53db0fe8254ac6589b4c7f8ff8e4d00b880a3a56`, SHA256 verified `de84bd34266d0bcf78b7a33c94e603611ad29df3eacf8cc24cec411466d141c9`). Telemetry disabled. Initialized with `rtk init --agent antigravity` (v1.4.0 creates `.agents/plugins/rtk/{plugin.json,hooks.json,rules/AGENTS.md}` instead of `.agents/rules/antigravity-rtk-rules.md`).
    2. `obra/superpowers`: commit `522986dabe61efd8bee711a6ffe30df679cf6195` (`agy plugin install https://github.com/obra/superpowers`, 15 skills installed under `~/.gemini/config/plugins/superpowers`).
    3. `frontend-design` (`anthropics/skills`): commit `719bc4d770751e89b8937629f83a2f87bcdef070` copied to `.agents/skills/frontend-design/`.
    4. `rust-review` (`trailofbits/skills`): commit `c8b882174a4a67ef0ff56ea9eb1f02fd62e764e5` copied to `.agents/skills/rust-review/`.
- **Phase 2 (Scaffold):**
  - `.gitignore` ignoring `target/`, `node_modules/`, `dist/`, `src-tauri/gen/`, `.env*`, `*.log`, `*.local`.
  - Root `Cargo.toml` workspace (resolver 2, edition 2021) + `Cargo.lock` (379 packages):
    - `crates/exec-core` (empty lib placeholder — Step 2 implements Spec M0)
    - `crates/windows-backend` (empty lib placeholder; `#[cfg(windows)]` module and `[target.'cfg(windows)'.dependencies]` section)
    - `crates/planner` (empty lib placeholder)
    - `src-tauri` (Tauri v2 `2.13.1`, `tauri-build 2.8.1`, `OrbWindow` frameless/transparent/always-on-top/no-shadow, placeholder matte orb icons, `capabilities/default.json` with `core:default` and `core:window:allow-start-dragging`)
  - Frontend in `src/`: React `19.3.1`, TypeScript `7.1.2`, Tailwind CSS `4.3.5` (`@tailwindcss/vite`), `motion` `15.0.3`, Vite `8.4.6`, `@tauri-apps/api` `2.13.0`, `@tauri-apps/cli` `2.13.1`. `package-lock.json` generated cleanly (`0 vulnerabilities`, no `--legacy-peer-deps`).
  - Minimal static SVG+CSS `VoiceOrb` placeholder (`#0F0F11` matte graphite core, `#FF7A45` accent ring, draggable region). No Three.js/WebGL.
  - Added `src/vite-env.d.ts` (`/// <reference types="vite/client" />`) for strict side-effect CSS imports.
- **Phase 3 (CI):**
  - `.github/workflows/ci.yml` with `linux-check` (`ubuntu-latest`) and `windows-build` (`windows-latest`, MSVC, `npx tauri build`, uploads `ovr1d3.exe` and NSIS installer as artifact `ovr1d3-windows-x86_64`, no GitHub Release).

### Verification Summary (Linux Host — Fedora 45)
- `GEMINI.md`, `docs/specs/interface.md`, and all `.agents/rules/*.md` (`frontend-ui.md`, `rust-windows.md`, `workflow-and-testing.md`): **PASS** (non-empty; valid YAML frontmatter on all rules).
- `.github/workflows/ci.yml`: **PASS** (`linux-check` installs `libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev` before `cargo clippy --workspace --all-targets -- -D warnings`).
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (0 warnings across `exec-core`, `windows-backend`, `planner`, `src-tauri`)
- `cargo test --workspace`: **PASS** (0 passed, 0 failed across unit & doc tests for `exec-core`, `ovr1d3`, `ovr1d3_lib`, `planner`, `windows-backend`)
- `npx tsc --noEmit`: **PASS** (0 errors)
- `npm run build`: **PASS** (`vite build` succeeded in 411ms)

### Open Issues / Notes
- `cargo-xwin` (mentioned in `.agents/rules/workflow-and-testing.md`) is not yet installed; install before Windows backend milestones if Linux→MSVC cross-check is desired.
- `rtk` v1.4.0 uses the plugin layout `.agents/plugins/rtk/rules/AGENTS.md` (no YAML frontmatter) instead of `.agents/rules/antigravity-rtk-rules.md`.
- Minor placeholder alignment for future UI milestone: `OrbWindow` in `src-tauri/tauri.conf.json` is `220×220` (`interface.md` specifies `180×140`), and `VoiceOrbState` uses `working | paused` instead of `thinking | speaking`.
- Windows runtime checks have **not** been run yet (Linux host). Verify the `windows-build` CI artifact on Windows once pushed.

---

## Step 2 — `crates/exec-core` (Spec M0)
**Status:** PASS on Linux host (all workspace gates green; 13/13 unit tests passing).

### Completed
- Implemented `crates/exec-core` per `docs/specs/execution.md` with zero Windows or Tauri dependencies (`serde` `1.0.230` with `derive` and `serde_json` `1.0.157` from existing `Cargo.lock`):
  - `crates/exec-core/Cargo.toml` (workspace version/edition/license inherited + `serde`, `serde_json`)
  - `crates/exec-core/src/lib.rs`
  - `crates/exec-core/src/types.rs` (`Mode`, `Rect`, `Element`, `Snapshot`, `Direction`, `Action` with `deny_unknown_fields`, `Outcome`)
  - `crates/exec-core/src/policy.rs` (`Verdict`, `Config`, `is_blocked_window`, `mode_allows`, `check`)
  - `crates/exec-core/src/engine.rs` (`Backend`, `Turn`, `Planner`, `Human`, `TaskResult`, `describe`, `retarget`, `check_after_reread`, `redact`, `run`)
  - `crates/exec-core/src/tests.rs` (11 base tests from spec + 2 dedicated extra safety tests)
- **Deviations / notes vs verbatim spec snippet (no behavior changes):**
  - Collapsed identical `Allow` branches in `policy::check` (`PressKeys`) to satisfy `clippy::if_same_then_else` on `clippy 0.1.101` (`-D warnings`).
  - Changed `retarget` to `pub(crate)` and extracted the re-read `Verdict::Block` / unapproved `Verdict::Ask` check into `pub(crate) fn check_after_reread` so `src/tests.rs` can directly unit-test the defense-in-depth `Allow -> Ask` guard (with current `policy::check` rules, `retarget` already pins `app`, `title`, `role`, `name`, `is_password`, and `enabled`, making `Allow -> Ask` unreachable solely through `engine::run`).
  - Formatted files with `cargo fmt --all`.

### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (0 warnings; `Finished dev profile`)
- `cargo test --workspace`: **PASS** (`exec-core`: `13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`; all other workspace crates & doc-tests: `0 passed; 0 failed`)
  - 11 base tests: `background_mode_cannot_press_keys`, `declined_send_never_runs`, `dry_run_executes_nothing`, `nothing_runs_if_the_button_changed_during_approval`, `password_field_is_blocked_even_if_user_would_approve`, `programs_and_trash_ask_first`, `repeated_action_ends_the_task`, `risk_rules`, `shell_window_is_hidden_from_the_model_and_untouchable`, `stop_prevents_any_action`, `tool_calls_parse`.
  - 2 dedicated extra safety tests: `retarget_rejects_element_that_became_password` (direct `retarget()` checks in both directions for `SetText` + end-to-end `engine::run` check with `PointAt`, which `policy::check` allows on password fields), `unapproved_ask_after_reread_is_blocked` (verifies `check_after_reread` rejects unapproved `Verdict::Ask` and `Verdict::Block`, while allowing already-approved `Verdict::Ask` and `Verdict::Allow`).

### Open Issues / Notes
- Same Step 1 notes still apply (`cargo-xwin` not yet installed, `rtk` plugin rule layout, future `OrbWindow` / `VoiceOrbState` alignment, and Windows runtime checks deferred to Windows CI / hardware).

### Next Milestone
- **Step 3:** `crates/planner` connector + typed Command Bar (completed below).

---

## Step 3 — Model Connector, Secret Store & Typed Command Bar
**Status:** PASS on Linux host (offline unit tests + frontend build green; Windows Credential Manager verified against `windows 0.101.0` crate source, runtime/CI verification pending push).

### Completed
- **Phase 1 (Spec):**
  - Added [docs/specs/connector.md](docs/specs/connector.md) covering Gemini REST v1beta + OpenAI-compatible (Groq) wire formats, pure-`rustls` HTTP stack, zero hard-coded model IDs, `Planner` prompts/14 tools/token budget/rate-limit fallback, `SecretStore`, Tauri IPC, and test plan.
- **Phase 2 (`crates/planner` + `crates/windows-backend`):**
  - `crates/planner`:
    - `types.rs`: `Provider` (`Gemini`, `Groq`), zeroizing `ApiKey` (redacted `Debug`), `ModelInfo`, `ProviderTarget`, `ConnectorError`, `scrub_secret`.
    - `prompt.rs`: Verbatim `SYSTEM_PROMPT` & `OUTLINE_PROMPT` from `docs/specs/execution.md` §6, all 14 tool schemas (OpenAI & Gemini uppercase-schema formats), strict `parse_action` into `exec_core::types::Action`, and `format_user_message` enforcing the ~6,000-token cap (trimming oldest log lines, long element values/names, trailing elements, and plan lines as last resort).
    - `providers.rs`: `GeminiBackend` (`x-goog-api-key` header, `functionCallingConfig.mode = "ANY"`, `inlineData` PNG, live `/models` filtering) and reusable `OpenAiCompatBackend` (`Authorization: Bearer`, `tool_choice: "required"`, `parallel_tool_calls: false`, multimodal `image_url`, live `/models` filtering) ready for NIM & OpenRouter in Step 10.
    - `connector.rs`: `reqwest` `0.13.6` with `rustls-no-provider` + `rustls` `0.23.49` (`ring`, avoiding `cmake`/`nasm` requirements of `aws-lc-rs`), `list_models`, `test_key`, `chat_once`, `plan_outline`, `plan_next_action` (single retry on 0 tool calls, first-pick on multiple), and `MultiProviderPlanner` implementing `exec_core::engine::Planner` with `RateLimited` fallback to backup provider.
    - `examples/smoke.rs`: manual CLI live smoke test reading `GEMINI_API_KEY` / `GROQ_API_KEY` from env vars (never hardcoded).
  - `crates/windows-backend/src/secret_store.rs`:
    - `SecretStore` trait (`0VR1D3/<provider>` targets).
    - `#[cfg(windows)]`: `WindowsCredentialStore` using `windows 0.101.0` (`CredWriteW`, `CredReadW`, `CredDeleteW`, `CredFree`, `CRED_TYPE_GENERIC`, `CRED_PERSIST_LOCAL_MACHINE`, `CRED_MAX_CREDENTIAL_BLOB_SIZE` check, RAII `CredGuard`, `Zeroizing` buffers). Signatures verified directly against `windows-0.101.0` crate source.
    - `#[cfg(not(windows))]`: session-only `MemorySecretStore` (never writes to disk, `.env`, JSON, or `localStorage`).
- **Phase 3 (`src-tauri` + `src/`):**
  - Enabled `tray-icon` on `tauri` with menu (`Command Bar`, `Settings...`, `Quit 0VR1D3`).
  - Kept `OrbWindow` (`180×140` matching `interface.md`) as the only always-alive window; lazily creates/destroys `CommandBarWindow` (frameless matte `#0F0F11`, `580px` wide, dynamic height resize for response/status drawer, 4-mode selector `Dry | Guide | Bg | Drive` mapped verbatim to `exec_core::types::Mode`, `Esc ×2` badge) and `SettingsWindow` (single-screen matte provider/key setup, masked input cleared immediately on save, `Test Key`, `Refresh Models`, live Planner/Vision dropdowns, privacy notice from `interface.md`, read-only safety summary).
  - Added Tauri commands: `get_app_state`, `set_active_mode`, `set_active_provider`, `set_active_models`, `save_api_key`, `has_api_key`, `delete_api_key`, `test_provider_key`, `list_provider_models`, `send_typed_chat`, `open_command_bar`, `toggle_command_bar`, `close_command_bar`, `resize_command_bar`, `open_settings`, `close_settings`. Raw API keys are never returned to the frontend.
- **Phase 4 (Offline Tests):**
  - 10 offline unit tests in `crates/planner/src/tests.rs` using a local `std::net::TcpListener` HTTP/1.1 test server (Gemini & Groq model filtering, multi-tool first-pick, unknown/extra-arg rejection, zero-tool retry-once, `InvalidKey` & secret redaction, `429` Gemini→Groq fallback, token-budget trimming, `chat_once`, all 14 tool schemas).
  - 2 unit tests in `crates/windows-backend/src/secret_store.rs`.

### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (0 warnings; `Finished dev profile`)
- `cargo test --workspace`: **PASS**
  - `exec-core`: `13 passed; 0 failed; 0 ignored`
  - `planner`: `10 passed; 0 failed; 0 ignored`
  - `windows-backend`: `2 passed; 0 failed; 0 ignored`
  - `ovr1d3` / doc-tests: `0 passed; 0 failed`
- `npx tsc --noEmit`: **PASS** (0 errors)
- `npm run build`: **PASS** (`vite build` succeeded in 353ms; `dist/assets/index-BUGb9VHd.js 353.76 kB`)

### Open Issues / Notes
- `rustls 0.23.49` deprecates `rustls::crypto::ring::default_provider()` (no post-quantum support). Scoped `#[allow(deprecated)]` applied in `crates/planner/src/connector.rs` because `aws-lc-rs` requires `cmake`/`nasm` which are absent on this Linux host.
- `WindowsCredentialStore` (`#[cfg(windows)]`) was verified against the `windows 0.101.0` crate source on disk, but Windows compilation and runtime testing await GitHub Actions CI (`windows-build`) and execution on Windows.
- Live Gemini & Groq API verification requires the user to run `crates/planner/examples/smoke.rs` with their own `GEMINI_API_KEY` / `GROQ_API_KEY`.
- `cargo-xwin` is not installed yet on the Linux host.

### Post-Smoke-Test Filter Fix (Step 3 follow-up)
- **Gemini filtering (`crates/planner/src/providers.rs`):** Restricted `is_usable_gemini_model` to `generateContent` models prefixed `gemini-` or `gemma-` (excluding specialized/Interactions-API-only agents like `antigravity-*`, plus `native-audio`, `-live`/`live-`, `bidi`, `deep-research`, `-image`, `interactions`, `tts`, `embedding`, `imagen`, `veo`, `lyria`, `robotics`, `computer-use`). Added `gemini_model_rank` so stable `gemini-*` models rank ahead of preview/exp and `gemma-*`.
- **Groq filtering (`crates/planner/src/providers.rs`):** Preserves all active chat/tool-capable models including namespaced IDs (`meta-llama/*`, `qwen/*`, `openai/*`) while excluding non-chat models (`whisper`, `speech`, `tts`, `guard`, `orpheus`, `embed`, `moderation`, `playai`, `compound`). Added `groq_model_rank` so flagship/instruction families rank ahead of small/regional models such as `allam-2-7b`.
- **Smoke test (`crates/planner/examples/smoke.rs`):** Prints the first 10 filtered model IDs, falls back on unsupported-API HTTP 400 (with logging) during `chat_once`, adds a real `plan_next_action` tool-call test on a synthetic Notepad snapshot, and keeps the invalid-key test.
- **Note on Groq count:** `OpenAiCompatBackend::list_models` never dropped `/` IDs; `allam-2-7b` appeared first previously solely due to alphabetical sorting. Printing the first 10 filtered IDs in `smoke.rs` makes the exact live model list visible.
- **Verification:** `cargo fmt --all -- --check` PASS, `cargo clippy --workspace --all-targets -- -D warnings` PASS (0 warnings), `cargo test --workspace` PASS (`exec-core`: 13, `planner`: 10, `windows-backend`: 2, `ovr1d3`/doc-tests: 0).

### Gemini Version Sorting, Transcribe Filter & 404 Fix (Step 3 follow-up)
- **Live smoke status:** Groq passed 100% (`chat_once` + `plan_next_action` + invalid key). Gemini hit HTTP 404 on older `gemini-2.5-flash` and listed `gemini-3.5-transcribe`.
- **`crates/planner/src/providers.rs`:**
  - Excluded `transcribe` models from Gemini's chat/planner list (reserved for Step 8 voice).
  - Updated `gemini_model_rank` with numeric `(major, minor)` version parsing to sort newest-first (descending version), preferring `gemini-*` over `gemma-*`, stable over `preview`/`exp`, and standard `flash` ahead of general/`lite`.
  - Mapped HTTP `404` (`StatusCode::NOT_FOUND`) to `ConnectorError::ModelUnavailable { provider, message }`.
- **`crates/planner/src/types.rs`:** Added `ConnectorError::ModelUnavailable`.
- **`crates/planner/examples/smoke.rs`:** Falls back to the next listed model (up to 5 attempts) on `ModelUnavailable` (404) or unsupported-API 400 errors, logging why, then runs `plan_next_action` on the working model.
- **`crates/planner/src/tests.rs`:** Expanded `gemini_lists_and_filters_usable_models` (`3.8`/`3.5` sorted ahead of `2.5`; `gemini-3.5-transcribe` excluded) and added `http_404_maps_to_model_unavailable`.
- **Verification:** `cargo fmt --all -- --check` PASS, `cargo clippy --workspace --all-targets -- -D warnings` PASS (0 warnings), `cargo test --workspace` PASS (`exec-core`: 13, `planner`: 11, `windows-backend`: 2, `ovr1d3`/doc-tests: 0).

### `limit: 0` Paid-Tier Detection & Gemini Family Priority (Step 3 follow-up)
- **Live smoke status:** Groq 100% PASS; Gemini `/models` + 404 skip working, but `gemini-4-carbon` returned HTTP 429 with `limit: 0` on Free Tier keys.
- **`crates/planner/src/providers.rs`:**
  - Added `is_zero_quota_error` to classify Gemini HTTP 429 errors containing `limit: 0` (or `quota_limit_value: "0"`) as `ConnectorError::ModelUnavailable` (`"This model requires a paid tier on your API key (...)"`) while keeping real RPM/TPM/RPD limits as `ConnectorError::RateLimited`.
  - Updated `gemini_model_rank` variant tiers so fast/free-tier-friendly families (`helium`, `hydrogen`, `flash` > `flash-lite` > general) rank ahead of paid-only heavy reasoning tiers (`neon`, `carbon`) and deprecated tiers (`argon`). All models remain selectable in Settings.
- **`crates/planner/examples/smoke.rs`:** Updated comment noting `limit: 0` 429 skipping via `ModelUnavailable` (up to 5 attempts).
- **`crates/planner/src/tests.rs`:** Added `gemini_429_limit_zero_maps_to_model_unavailable_while_normal_429_stays_rate_limited` and `gemini_ranks_free_tier_fast_families_ahead_of_paid_reasoning_tiers`.
- **Verification:** `cargo fmt --all -- --check` PASS, `cargo clippy --workspace --all-targets -- -D warnings` PASS (0 warnings), `cargo test --workspace` PASS (`exec-core`: 13, `planner`: 13, `windows-backend`: 2, `ovr1d3`/doc-tests: 0).

### Gemini 4 Thinking, Timeouts, Thought-Part Filtering & Reqwest Root Causes (Step 3 follow-up)
- **Live smoke status:** Groq 100% PASS; Gemini `list_models` & `invalid key` PASS, but `gemini-4-helium` timed out / errored at 30s without showing the underlying `reqwest` source chain.
- **`crates/planner/src/connector.rs`:**
  - Configured `connect_timeout(15s)`, `timeout(90s)`, `tcp_keepalive(30s)`, `http2_keep_alive_interval(20s)`, `http2_keep_alive_while_idle(true)`, and `pool_idle_timeout(30s)`.
  - Extended `MultiProviderPlanner` (`outline` and `next_action`) to fall back from primary to backup on `ConnectorError::Network` as well as `RateLimited`.
- **`crates/planner/src/providers.rs`:**
  - Added `format_error_chain` + `format_reqwest_cause` tagging `[timeout]`, `[connect]`, `[request]` and walking `std::error::Error::source()` with `scrub_secret`.
  - Added `send_with_stale_retry` to retry once on stale-connection / closed-stream transport errors (never on timeouts or after actions).
  - For Gemini 4 models (`gemini-4-*` or `gemini-helium`), sets `generationConfig.thinkingConfig = { "thinkingLevel": "low" }`, omits `temperature`, and sets `maxOutputTokens: 2048` (retrying once without `thinkingConfig` if HTTP 400 rejects it).
  - Filtered out any response part with `"thought": true` before reading `text` or `functionCall`.
- **`crates/planner/examples/smoke.rs`:** Prints elapsed time on each test step and retries up to 5 candidates on `ModelUnavailable`, unsupported-API HTTP 400, or timeout errors (logging full root cause).
- **`crates/planner/src/tests.rs`:** Added 4 tests (`reqwest_root_cause_includes_tags_and_source_chain_and_scrubs_secret`, `gemini_4_payload_sets_low_thinking_omits_temperature_and_sets_output_cap`, `gemini_parser_skips_thought_parts_for_text_and_tool_calls`, `multi_provider_planner_falls_back_on_primary_network_failure`).
- **Verification:** `cargo fmt --all -- --check` PASS, `cargo clippy --workspace --all-targets -- -D warnings` PASS (0 warnings), `cargo test --workspace` PASS (`exec-core`: 13, `planner`: 17, `windows-backend`: 2, `ovr1d3`/doc-tests: 0).

### Next Milestone
- **Step 4:** `windows-backend` `observe()` + `DryRun` & `Guide` (Spec M1–M2) — completed below.

---

## Step 4 — `windows-backend` `observe()`, `DryRun` & Native Win32 `GuideOverlay` (Spec M1–M2)
**Status:** PASS on Linux host (all workspace gates green; Win32 API signatures verified directly against `windows 0.101.0` crate source; Windows MSVC CI build and runtime M1/M2 verification pending push).

### Completed
- **Phase 1 (`crates/windows-backend` — M1 read-only `observe()`):**
  - Added `exec-core` dependency and exact `windows 0.101.0` features under `[target.'cfg(windows)'.dependencies]` (`Win32_Foundation`, `Win32_Graphics_Dwm`, `Win32_Graphics_Gdi`, `Win32_Security`, `Win32_Security_Credentials`, `Win32_System_Com`, `Win32_System_LibraryLoader`, `Win32_System_Ole`, `Win32_System_StationsAndDesktops`, `Win32_System_Threading`, `Win32_UI_Accessibility`, `Win32_UI_HiDpi`, `Win32_UI_WindowsAndMessaging`). Verified every Win32 signature, constant type, and `windows::core` / `windows-strings` API directly against unpacked crate source.
  - `model.rs`: shared cross-platform caps (`MAX_ELEMENTS = 120`, `MAX_NAME_CHARS = 80`, `MAX_VALUE_CHARS = 200`, `MAX_WALK_NODES = 2_000`), Unicode-safe truncation, password redaction (`is_password = true => value = None`), `format_window_list` hiding blocked-window titles via `exec_core::policy::is_blocked_window`, `VirtualDesktop` normalization (negative multi-monitor coordinates), `compute_overlay_layout`, `scale_for_dpi`, `snapshot_fingerprint`, `snapshot_contains_text`, and `format_overlay_label`.
  - `uia_worker.rs` (`#[cfg(windows)]`): Per-Monitor DPI Aware V2 initialization, dedicated COM MTA worker thread (`CoInitializeEx(None, COINIT_MULTITHREADED)` + `CoCreateInstance(&CUIAutomation, None, CLSCTX_ALL)`), strict **3-second timeout** per call with wedged-thread abandonment and fresh-thread respawn, lock screen / UAC desktop accessibility check (`OpenInputDesktop` + `UOI_NAME == "Default"`), process token elevation detection (`OpenProcessToken` + `TokenElevation`, fail-closed on `ERROR_ACCESS_DENIED`), UWP `ApplicationFrameHost.exe` unwrapping for Calculator/Settings, runtime ID `key` extraction via `GetRuntimeId` `SAFEARRAY`, blocked/own/elevated element-walk skipping, `list_windows` (filtering cloaked windows via `DWMWA_CLOAKED`), `focus_window`, target window tracking (ignoring 0VR1D3's own windows and switching on new dialogs from the same PID), and `set_window_exclude_from_capture` (`WDA_EXCLUDEFROMCAPTURE`).
  - `backend.rs`: cross-platform `WindowsBackend` implementing `exec_core::engine::Backend` with read-only Step 4 scope (`observe`, `list_windows`, `focus_window`, `wait_for`, and `point_at` only; all write/input actions explicitly rejected—zero `SendInput` or UIA invoke/set_value wired).
- **Phase 2 (`crates/windows-backend` — M2 native Win32 `GuideOverlay`):**
  - `guide_overlay.rs` (`#[cfg(windows)]`): pure Win32 layered click-through window (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`) with `WDA_EXCLUDEFROMCAPTURE`, dedicated message-pump thread, 32-bit premultiplied BGRA DIB rendering (`2px #FF7A45` box + `rgba(255,122,69,0.08)` inner tint + `#161619` pill label with `1px #FF7A45` border and `#F4F4F5` text rendered via isolated alpha-coverage scratch DIB), monitor-aware DPI scaling (`MonitorFromPoint` + `GetDpiForMonitor`), and multi-monitor negative coordinate support.
  - `Guide` mode `perform(Action::PointAt)` displays the overlay, polls `observe()` every ~300 ms up to 60 s checking `cancel` every 50 ms, and hides the overlay before returning.
- **Phase 3 (Examples, Tauri Wiring, UI & CI):**
  - Added standalone test examples `crates/windows-backend/examples/dump.rs` (M1) and `crates/windows-backend/examples/guide_test.rs` (M2).
  - Updated `.github/workflows/ci.yml` (`windows-build`) to build `dump.exe` and `guide_test.exe` (`cargo build --release -p windows-backend --examples`) and upload them in `ovr1d3-windows-x86_64`.
  - Updated `src-tauri/src/lib.rs` to enable Per-Monitor DPI Aware V2 at startup, apply `WDA_EXCLUDEFROMCAPTURE` to `OrbWindow`, `CommandBarWindow`, and `SettingsWindow` (using `isize` HWND bridge across `tauri`'s `windows 0.62` and `windows-backend`'s `windows 0.101`), and add `start_task` / `stop_task` running `exec_core::engine::run` on a dedicated background thread for `DryRun` and `Guide` only.
  - Updated `src/lib/ipc.ts` and `src/components/CommandBarWindow.tsx` with the compact 3-line execution sub-drawer (previous step `✓`, active step + `Stop` button, status/mode) and clear guard for `Background`/`Drive` modes.
- **Phase 4 (Cross-Platform Tests):**
  - Added 7 unit tests in `crates/windows-backend/src/model.rs` (element/name/value capping with UTF-8, password redaction, blocked-window title hiding in `list_windows`, negative virtual-desktop normalization, overlay layout with negative monitor and top-edge flip, right-edge clamping & DPI scaling, label & fingerprint helpers).
  - Added 2 tests in `crates/windows-backend/src/backend.rs` (`windows_backend_blocks_write_actions_in_step_4`, `dry_run_and_guide_engine_integration`).

### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (0 warnings; no issues found)
- `cargo test --workspace`: **PASS** (`41 passed; 0 failed`)
  - `exec-core`: `13 passed; 0 failed; 0 ignored`
  - `planner`: `17 passed; 0 failed; 0 ignored`
  - `windows-backend`: `11 passed; 0 failed; 0 ignored`
  - `ovr1d3` / `ovr1d3_lib` / doc-tests: `0 passed; 0 failed`
- `npx tsc --noEmit`: **PASS** (0 errors)
- `npm run build`: **PASS** (`vite build` succeeded in 260ms; `dist/assets/index-Cp-TxpaO.js 355.31 kB`)

### Open Issues / Notes
- Windows MSVC compilation (`uia_worker.rs`, `guide_overlay.rs`, `dump.exe`, `guide_test.exe`, `ovr1d3.exe`) and runtime testing at 100%/150% DPI & dual monitors await pushing to GitHub Actions CI and running the `ovr1d3-windows-x86_64` artifact on Windows.
- `cargo-xwin` is not installed on this Linux host; Win32 signatures were checked directly against `windows-0.101.0` crate source in `~/.cargo/registry/src/`.
- Step 3's `rustls::crypto::ring::default_provider()` deprecation note still applies.

### Next Milestone
- After pushing and confirming Windows CI + M1 (`dump.exe`) & M2 (`guide_test.exe`) runtime checks on Windows: **Step 5** — Hooks, Stop (`Esc ×2`), Pause, and Physical Approval Card (Spec M3).

### Step 4 Follow-Up — Windows WebView2 Window Crashes & DryRun/Guide Latency (Phase A)
**Status:** PASS on Linux host (`45/45` workspace tests, clippy/fmt/tsc/build green). Windows re-test pending push and CI artifact run.

#### Completed
- **Bug Fix 1 — Eliminated WebView2 window-open crashes (`src-tauri/src/lib.rs`, `src/components/VoiceOrb.tsx`, `src/components/SettingsWindow.tsx`):**
  - Converted `open_command_bar`, `toggle_command_bar`, `close_command_bar`, `resize_command_bar`, `open_settings`, and `close_settings` to `async fn` commands so `WebviewWindowBuilder::build()` runs off Windows WebView2's synchronous IPC callback thread (per Tauri v2 docs).
  - Dispatched tray menu actions (`toggle_bar`, `open_settings`) via `tauri::async_runtime::spawn`.
  - Added `focus_existing_window` (`unminimize()`, `show()`, `set_focus()`) when target windows already exist instead of recreating them.
  - Removed panicking `.expect()` calls on `AppState::new()` / `run()` and logged errors cleanly on `build()`, `hwnd()`, `WDA_EXCLUDEFROMCAPTURE`, `unminimize()`, `show()`, `set_focus()`, and frontend IPC rejections.
- **Performance Fix 2 — Cut DryRun & Guide latency (`crates/exec-core`, `crates/planner`, `crates/windows-backend`, `src-tauri`, `src/`):**
  - Removed the separate blocking pre-loop `observe()` + `planner.outline()` round-trip in `exec_core::engine::run` (keeping `Planner::outline` trait method with default empty `Vec::new()`). Turn 1 now does **1 `observe()` + 1 LLM call**; `DryRun` never re-reads the screen after `next_action()`. All existing safety checks (`redact`, `mode_allows`, `policy::check`, `retarget`, `check_after_reread`) remain intact.
  - Applied A11y-Compressor UIA pruning: `model.rs` drops unnamed/valueless `custom`/`image` wrappers and deduplicates consecutive static `text` elements; `uia_worker.rs` prioritizes open modal/menu subtrees (`50009`/`50032`) using a priority queue (zero new Win32 APIs); `prompt.rs` drops unnamed/valueless container wrappers, deduplicates consecutive static `text`, prioritizes dialog/menu/popup elements, omits `= ""`, and omits empty `PLAN:`/`LOG:` boilerplate.
  - Tuned Gemini low-latency thinking configs in `providers.rs`: `thinkingBudget: 0` on `gemini-2.5-flash*`, `thinkingLevel: "minimal"` on `gemini-4-helium` / `gemini-helium` / earlier `gemini-3.*` Flash, and `thinkingLevel: "low"` on other Gemini 4 variants and `gemini-3.7`/`3.8` Flash, with automatic 1-time fallback without `thinkingConfig` on HTTP 400 (widened matcher for `thinkingBudget`/`thinkingLevel`).
  - Made `Connector`, `GeminiBackend`, and `OpenAiCompatBackend` `Clone` and reused `state.connector.clone()` in `start_task` so the shared `reqwest::Client` / TLS pool persists across commands.
  - Added `StepMetrics` (`step`, `observe_ms`, `llm_ms`, `total_ms`) and `Human::on_step_metrics` in `exec-core`, forwarded in `TaskUpdate` from `src-tauri`, and displayed as a subtle JetBrains Mono pill (`observe Xms · llm Yms`) in `CommandBarWindow`.
- **Documentation:** Created [docs/REFERENCES.md](docs/REFERENCES.md) documenting UFO², A11y-Compressor, EchoPath, DeltaReplay, Speculative Actions, AQuaUI, GUIPruner, VPI-Bench, CaMeL, Freefall (MIT), and Tauri v2 `WebviewWindowBuilder`.
- **Tests:**
  - Updated `nothing_runs_if_the_button_changed_during_approval` and `retarget_rejects_element_that_became_password` fixture screen sequences (no assertions weakened) to match single-read turn-1 flow.
  - Added `turn_one_skips_outline_and_emits_step_metrics` (`exec-core`), `finalize_snapshot_prunes_unnamed_wrappers_and_dedups_static_text` (`windows-backend`), `gemini_low_latency_thinking_configs_and_400_fallback` and `a11y_compressor_prunes_wrappers_dedups_text_and_prioritizes_dialogs` (`planner`), and updated `gemini_4_payload_sets_low_thinking_omits_temperature_and_sets_output_cap` for `gemini-4-helium` `"minimal"`.

#### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (0 warnings)
- `cargo test --workspace`: **PASS** (`45 passed; 0 failed`)
  - `exec-core`: `14 passed; 0 failed; 0 ignored`
  - `planner`: `19 passed; 0 failed; 0 ignored`
  - `windows-backend`: `12 passed; 0 failed; 0 ignored`
  - `ovr1d3` / `ovr1d3_lib` / doc-tests: `0 passed; 0 failed`
- `npx tsc --noEmit`: **PASS** (0 errors)
- `npm run build`: **PASS** (`vite build` succeeded in 246ms; `dist/assets/index-BtTT1oPW.js 355.91 kB`)

---

## Step 5 — Low-Latency Phase 0, Win32 Hooks, Stop/Pause & Physical Approval Card (Spec M3)
**Status:** PASS on Linux host (`54/54` workspace tests, `rust-review` findings fixed, clippy/fmt/tsc/build green). Windows MSVC CI build and physical M3 hardware tests (`Esc ×2`, pause/resume, synthetic click rejection) pending push & Windows run.

### Completed
- **Phase 0 (Kill 1.5-minute latency & update `docs/REFERENCES.md`):**
  - **Mode-filtered tool schemas (`crates/planner/src/prompt.rs`, `providers.rs`):** Added `tool_specs_for_mode`, `openai_tools_json_for_mode`, and `gemini_tools_json_for_mode` backed directly by `exec_core::policy::mode_allows`. In `Guide` mode only `list_windows`, `wait_for`, `screenshot`, `point_at`, `ask_user`, and `finish` are sent, with an explicit prompt line stating `Guide` mode can only point (`point_at`).
  - **Fast-fail timeouts & attempt telemetry (`crates/planner/src/connector.rs`, `crates/exec-core/src/engine.rs`, `src-tauri/src/lib.rs`, `src/components/CommandBarWindow.tsx`):** Replaced 90s client wait with per-request `.timeout(...)` using **15s** primary timeout when a backup provider is configured and **30s** single-provider (or final backup) timeout. Added `Planner::last_attempt_summary` / `StepMetrics.attempt_summary` logging exact per-attempt `provider/model status ms` (e.g. `gemini/gemini-4-helium timeout 15004ms -> groq/llama-3.3-70b-versatile ok 620ms`) to stderr and the Command Bar timing pill.
  - **UIA batch caching (`crates/windows-backend/src/uia_worker.rs`, `Cargo.toml`):** Added `Win32_System_Variant`, `Win32_System_SystemInformation`, and `Win32_UI_Input_KeyboardAndMouse` features (verified against `windows-0.101.0` crate source). Upgraded `observe_on_mta_thread` to use `IUIAutomationCacheRequest` (`Name`, `ControlType`, `BoundingRectangle`, `IsEnabled`, `IsPassword`, `IsOffscreen`, `RuntimeId`, `Value`, plus `UIA_ValuePatternId`) with `BuildUpdatedCache` and `FindAllBuildCache(TreeScope_Children, ...)` to cut cross-process COM RPC calls. Password fields fail closed when `is_password` is true or unknown.
  - **References (`docs/REFERENCES.md`):** Appended Microsoft Learn `IUIAutomationCacheRequest`, `arXiv:2605.29397`, `arXiv:2607.28399`, `arXiv:2605.26546`, and `arXiv:2612.26032`.
- **Phase 1 (Dedicated Win32 Hooks, Stop & Pause — `crates/windows-backend`):**
  - `safety_state.rs` (cross-platform lock-free `SafetyState`): shared `OVR1D3_EXTRA_INFO` constant, `is_physical_keyboard_event` / `is_physical_mouse_event`, SeqLock-protected tear-free `AtomicMouseSample`, double-`Esc` (`<= 500 ms`) kill switch, rebindable stop hotkey VK code, `Drive`-mode pause on physical input (clearing only on Resume or new task), sticky `cancel` cleared only on `start_new_task`, single-`Esc` decline during active approval without killing the task, and `verify_physical_click` enforcing freshness (`<= 500 ms`), bounds containment, no newer/same-ms synthetic click, and atomic single-use consumption.
  - `hooks.rs` (`#[cfg(windows)]`): dedicated `WH_KEYBOARD_LL` + `WH_MOUSE_LL` message-pump thread (`PeekMessageW`/`GetMessageW`/`PostThreadMessageW(WM_QUIT)`), lock-free/alloc-free callbacks always returning `CallNextHookEx` (never swallowing `Esc`). Clean no-op handle on non-Windows hosts (`start_input_hooks()`).
- **Phase 2 (Lazy `ApprovalCardWindow` & `Human` wiring — `src-tauri` + `src/`):**
  - Added `src/components/ApprovalCardWindow.tsx` (matte `#161619`, `420px` wide, `3px #FF7A45` 60s countdown bar, `HIGH RISK` `#E11D48` pill, `#0F0F11` Action/Target/Reason inset, `Cancel (Esc)`, `Approve Action` never auto-focused with `Enter`/`Space` disabled and `detail === 0` UI guard).
  - Wired `TauriHuman::approve` (async lazy window creation, `WDA_EXCLUDEFROMCAPTURE`, 60s Rust-enforced auto-decline, physical-only verification against `GetWindowRect` + clamped button rect, keeps waiting and emits warning on rejected synthetic/stale click) and `TauriHuman::wait_while_paused`.
  - Added `resume_task`, `get_pending_approval`, `submit_approval` commands, updated `CommandBarWindow` with **Resume** + **Stop** controls and `attempt_summary` timing pill, and added `"ApprovalCardWindow"` to `src-tauri/capabilities/default.json`.
  - **Hard Safety Rule respected:** Zero `SendInput` input wired in production `perform()` / `WindowsBackend`. The only `SendInput` code in Step 5 is inside `examples/m3_hook_test.rs`.
- **Phase 3 (Test Apps & CI Artifact):**
  - Added `crates/windows-backend/examples/safety_test_app.rs` (text box, `ES_PASSWORD` box, `Send` and `Delete` buttons with timestamped action log, reusable for M4/M8).
  - Added `crates/windows-backend/examples/m3_hook_test.rs` (`Esc ×2` stop latency test, `Drive` pause/resume test, synthetic `SendInput` click rejection vs real physical click acceptance).
  - Updated `.github/workflows/ci.yml` (`windows-build`) to upload `safety_test_app.exe` and `m3_hook_test.exe` in `ovr1d3-windows-x86_64`.

### `rust-review` Security Audit Summary
Ran Trail of Bits `rust-review` Phase A scans + manual deep audit across `crates/windows-backend`, `crates/exec-core`, and `src-tauri/src` (clusters: `unsafe-boundary`, `concurrency-data-race`, `input-os-safety`). Findings fixed before commit:
1. **[HIGH — Logic/Race] Same-millisecond synthetic click window (`safety_state.rs`):** Changed `last_synth > click_ms` to `>=` so a synthetic click sharing the same `GetTickCount64` millisecond cannot bypass rejection.
2. **[HIGH — Concurrency] Non-atomic click consumption (`safety_state.rs`):** Replaced check-then-store on `last_consumed_click_plus_one` with a `compare_exchange_weak` loop so concurrent `submit_approval` calls can never double-consume one physical click.
3. **[MEDIUM — Unsafe FFI] `VARIANT` `VT_BYREF` confusion risk (`uia_worker.rs`):** Tightened `cached_runtime_id_key` from bitmask checks to exact equality `vt.0 == (VT_ARRAY.0 | VT_I4.0)` and added checked bounds arithmetic (`checked_sub`/`checked_add`, max 64 elements) in `key_from_safearray`.
4. **[MEDIUM — Safety/Privacy] Password status fail-closed (`uia_worker.rs`):** When both `CachedIsPassword()` and `CurrentIsPassword()` fail, value reads are now skipped (`password_unknown`).
5. **[MEDIUM — Validation/Observability] Empty/invalid approval bounds (`src-tauri/src/lib.rs`):** Added explicit `win_rect.w > 0 && win_rect.h > 0` check and emitted `ovr1d3://approval-warning` on tampered/invalid `button_rect`.
6. **[MEDIUM — `SAFETYDOC`] Hook callback contracts (`hooks.rs`, `uia_worker.rs`):** Added explicit `// SAFETY:` comments documenting pointer validity, `SAFEARRAY` ownership, and panic-free invariants.
7. **Also caught by unit test:** Fixed `classify_attempt_error` in `crates/planner/src/connector.rs` to parse bracket tag lists (`[timeout,request]`) instead of matching only literal `"[timeout]"`.

### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (0 warnings)
- `cargo test --workspace`: **PASS** (**54 passed; 0 failed**)
  - `exec-core`: `14 passed; 0 failed; 0 ignored`
  - `planner`: `21 passed; 0 failed; 0 ignored` (new: `mode_filtered_tool_schemas_guide_excludes_mutating_tools`, `multi_provider_planner_fast_fail_timeout_and_attempt_summary`)
  - `windows-backend`: `19 passed; 0 failed; 0 ignored` (new: 7 `safety_state` unit tests covering `Esc ×2`, timestamp 0, Drive pause/resume, rebindable stop key, injected/`OVR1D3_EXTRA_INFO` flags, physical approval gate incl. same-ms/stale/consumed/outside, single-Esc decline)
  - `ovr1d3` / `ovr1d3_lib` / doc-tests: `0 passed; 0 failed`
- `npx tsc --noEmit`: **PASS** (0 errors)
- `npm run build`: **PASS** (`vite build` succeeded in 211ms; `dist/assets/index-BUI2HfCO.js 361.76 kB`)

### Open Issues / Next Milestone
- Windows MSVC compilation and physical hardware testing of `m3_hook_test.exe`, `safety_test_app.exe`, and `ovr1d3.exe` (plus confirming latency drop from ~1.5 min on `Guide` tasks) await push + CI artifact run on Windows.
- Next milestone after Step 5 passes physically on Windows: **Step 6** — UIA Actions (`Background`), `SendInput` (`Drive`), and WGC (`screenshot`/`click_point`) (Spec M4–M6).

### Step 5 Windows MSVC Fix
- **CI Error Fixed (`crates/windows-backend/src/uia_worker.rs`):** Resolved `E0382: borrow of moved value: is_password_res` by evaluating `let password_unknown = is_password_res.is_err();` before `let is_password = is_password_res.unwrap_or(false);`.
- **Proactive Example Fix (`crates/windows-backend/examples/safety_test_app.rs`):** Fixed lurking `E0605` non-primitive cast on `hbrBackground` (`(COLOR_WINDOW.0 + 1) as isize as *mut core::ffi::c_void`, since `SYS_COLOR_INDEX.0` is `i32`).
- **Full `#[cfg(windows)]` Audit:** Verified all 16 `windows = "0.101.0"` feature flags, every `use windows::Win32::...` symbol, every raw pointer cast, and `IUIAutomationElement` cached-property method signatures directly against unpacked `windows-0.101.0` source.
- **Verification (Linux Host):** `cargo fmt --all -- --check` PASS, `cargo clippy --workspace --all-targets -- -D warnings` PASS (0 warnings), `cargo test --workspace` PASS (`54 passed; 0 failed`), `npx tsc --noEmit` PASS, `npm run build` PASS (`211ms`).

---

## Step 6 — Background UIA Actions, Drive `SendInput` & WGC Screenshots (Spec M4–M6)
**Status:** PASS on Linux host (`61/61` workspace tests, clippy/fmt/tsc/build green; all new Win32/WinRT/COM APIs and features verified directly against unpacked `windows-0.101.0` source). Windows MSVC CI build and runtime M4–M6 verification pending push & Windows run.

### Completed
- **Dependencies (`crates/windows-backend/Cargo.toml`):**
  - Added pure-Rust `png = "0.18.1"` via `cargo add`.
  - Added minimal verified `windows = "0.101.0"` features under `[target.'cfg(windows)'.dependencies]`: `Graphics_Capture`, `Graphics_DirectX`, `Graphics_DirectX_Direct3D11`, `Win32_Graphics_Direct3D`, `Win32_Graphics_Direct3D11`, `Win32_Graphics_Dxgi`, `Win32_Graphics_Dxgi_Common`, `Win32_System_WinRT`, `Win32_System_WinRT_Direct3D11`, `Win32_System_WinRT_Graphics_Capture`, `Win32_UI_Shell`.
- **Cross-Platform Helpers & Math (`crates/windows-backend/src/input_math.rs`):**
  - `CaptureMeta` (proportional downscale capped at `1280 px` wide, never upscales; exact `to_screen_point` inverse mapping across 100%/150% DPI & negative multi-monitor offsets).
  - `downscale_bgra_to_rgba` (handles D3D11 `RowPitch` padding, box-averaged downscale, swaps BGRA→opaque RGBA) and `encode_rgba_png` (`png 0.18.1`).
  - `interpolate_mouse_path` (smooth ease-in-out visible cursor trajectory landing exactly on target).
  - `parse_key_chord` (supports modifiers, navigation/extended keys, F1–F12, alphanumeric/punctuation; blocks `win` shortcuts as defense-in-depth).
  - `HeldInputTracker` (LIFO release order for RAII `Drop` guard).
  - `split_typing_chunks` (20-char Unicode chunks + `\r\n`/`\n`/`\r` → `Shift+Enter`).
  - `is_safe_app_query`, `is_safe_aumid`, `is_safe_http_url`, and `match_start_menu_app` (exact → prefix → substring; rejects raw paths, flags, shell metachars, and blocked shell apps).
- **Phase 1 — M4 UIA Actions & Safe Utilities (`uia_worker.rs`, `shell_apps.rs`, `backend.rs`):**
  - Extended dedicated COM MTA worker (`3s` timeout, abandon wedged thread → `Outcome::Unknown`, never auto-retry) with `invoke` (`InvokePattern` → `TogglePattern` → `SelectionItemPattern` → `ExpandCollapsePattern`), `set_value` (`ValuePattern::SetValue`, password fail-closed), `scroll` (`ScrollPattern`), `focus_element`, and `hit_test` (`WindowFromPoint` + `ElementFromPoint` + `ControlViewWalker` ancestor check).
  - Added `shell_apps.rs`: enumerates `FOLDERID_AppsFolder` AUMIDs plus `FOLDERID_CommonPrograms` / `FOLDERID_Programs` `.lnk` shortcuts, launches via `ShellExecuteW` with zero arguments (never passes strings to `cmd`/`powershell`/`CreateProcess`), and opens policy-approved `http://`/`https://` URLs.
  - Added `wait_for` (300 ms poll, max 30 s, cancel-checked) and post-action settle (unchanged fingerprint for 300 ms, max 3 s), returning `Outcome::NoChange` only for `click`, `set_text`, and `scroll`.
- **Phase 2 — M5 Drive `SendInput` Engine (`input_drive.rs`, `backend.rs`):**
  - Stamps every synthetic mouse/keyboard `INPUT` with `dwExtraInfo = OVR1D3_EXTRA_INFO` so `WH_KEYBOARD_LL`/`WH_MOUSE_LL` hooks never mistake 0VR1D3's actions for human takeover.
  - Smooth virtual-desktop cursor movement (`MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`, ~150 ms) checking `cancel`, `paused`, and foreground target along the path.
  - Foreground check before every `Drive` input + UIA hit-test returning `Outcome::Failed("covered")` if occluded.
  - Waits for physical `Ctrl`/`Alt`/`Shift`/`Win` release via `GetAsyncKeyState`, types in 20-char `KEYEVENTF_UNICODE` chunks (`\n` → `Shift+Enter`), implements `press_keys` chord execution, and wraps every held key/mouse button in an RAII `InputGuard` (`Drop` releases LIFO).
- **Phase 3 — M6 WGC `screenshot` & `click_point` (`wgc_capture.rs`, `backend.rs`):**
  - Single-window Windows Graphics Capture on a dedicated WinRT MTA thread (`CreateForWindow` + D3D11 hardware/WARP fallback + staging texture `CopyResource`/`Map` + pure-Rust PNG <= 1280 px wide). Never captures full desktop; 0VR1D3 windows remain excluded via `WDA_EXCLUDEFROMCAPTURE`.
  - Stores `CaptureMeta` on `WindowsBackend` and maps `click_point(x, y)` back to physical virtual-desktop coordinates in `Mode::Drive`.
- **Phase 4 — Tauri App, Command Bar, Examples & CI:**
  - Enabled `Mode::Background` and `Mode::Drive` in `src-tauri/src/lib.rs` and `src/components/CommandBarWindow.tsx` (highlighting `Drive` mode with `#FF7A45` border, status dot, and segmented pill per `docs/specs/interface.md`).
  - Added 3 standalone Windows verification examples: `crates/windows-backend/examples/m4_bg_test.rs`, `m5_drive_test.rs`, and `m6_paint_test.rs`.
  - Updated `.github/workflows/ci.yml` (`windows-build`) to upload `m4_bg_test.exe`, `m5_drive_test.exe`, and `m6_paint_test.exe` in `ovr1d3-windows-x86_64`.

### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (`No issues found`)
- `cargo test --workspace`: **PASS** (`61 passed` across 9 suites, 0 failed)
  - New tests (7): 6 in `input_math.rs` (100%/150% DPI & negative-monitor screenshot/click_point math, BGRA downscale & PNG encoding, smooth mouse path interpolation, key chord parser & LIFO `HeldInputTracker`, 20-char chunked typing & newline→`Shift+Enter`, Start Menu matcher shell/arg rejection + URL/AUMID validation) + 1 in `backend.rs` (`settle_helper_and_capture_meta_initialized`), plus updated `windows_backend_enforces_drive_mode_gates_and_clean_non_windows_errors`.
- `npx tsc --noEmit`: **PASS** (`No errors found`)
- `npm run build`: **PASS** (`vite v8.4.6` built in 225ms; `dist/assets/index-CcoUKxak.js 361.68 kB`)

### Open Issues / Next Milestone
- Windows MSVC compilation and physical M4–M6 runtime tests (`m4_bg_test.exe` against `safety_test_app.exe`, `m5_drive_test.exe` on Notepad + `Esc ×2` stress test, `m6_paint_test.exe` on Paint + inspecting `ovr1d3_m6_paint.png`) await push + CI artifact run on Windows.
- Next milestone after Step 6 passes on Windows: **Step 7** — End-to-end Planner (Spec M7).

### Step 6 Windows Test Bug Fixes (M4 / M5 / M6)
First Windows run confirmed core Win32 primitives worked (`M4 ValuePattern`, `M5 Esc ×2 stop + zero stuck modifiers`, `M6 WGC 1520x952 -> 1280x802`), and surfaced three targeted bugs fixed here:
1. **Fix 1 — M4 harness timing (`crates/windows-backend/examples/m4_bg_test.rs`):**
   - Moved `fg_before` / `cur_before` sampling to **immediately after** the 5-second countdown (right before `perform()`), locked target + ran initial `observe()` before countdown, and explicitly verified `fg_before != target_hwnd`, `fg_after == fg_before`, and `cur_after == cur_before` strictly across `perform()`.
   - Audited `Background` `click` / `set_text` / `scroll` paths: confirmed zero `SetForegroundWindow`, `SetFocus`, or `SendInput` calls (`SetForegroundWindow` exists only in `focus_hwnd`; `SetFocus` exists only inside `Drive` `set_text` fallback).
2. **Fix 2 — M5 Win11 Notepad `RichEditD2DPT` pacing & test flush polling (`input_math.rs`, `input_drive.rs`, `backend.rs`, `examples/m5_drive_test.rs`):**
   - Replaced instantaneous 20-char `SendInput` burst with per-character `KEYEVENTF_UNICODE` pacing (`CHAR_PACING_MS = 8 ms`, grouping surrogate pairs intact via `utf16_char_units`) while keeping the 20-char chunk checks and checking `cancel`/`paused`/foreground per character.
   - Added `replace_text_via_drive` (`Ctrl+A` → `50 ms` settle → `BackSpace` → `50 ms` settle → paced chunked typing) and wired it into both `backend.rs` (`Drive` `set_text` fallback) and `m5_drive_test.rs`.
   - Updated `press_key_chord` to drop `InputGuard` (releasing modifiers) + `20 ms` settle before returning.
   - Updated `m5_drive_test.rs` to wait for Enter release, focus/verify Notepad foreground before each run, click the editor once on run 1, poll disk every `100 ms` up to `2.5 s` for Notepad's async flush, and print `expected_len`, `disk_len`, `expected`, and `actual` on mismatch.
3. **Fix 3 — M6 `last_capture` preservation (`backend.rs`, `examples/m6_paint_test.rs`):**
   - Fixed `focus_window` and `set_target_hwnd` so `self.last_capture` is cleared **only** when switching to a different `target_hwnd` (re-focusing Paint after picking Brush/Pencil now preserves `last_capture` while switching apps still invalidates stale capture metadata).
   - Updated `m6_paint_test.rs` to log refocus warnings and explicitly assert `last_capture_meta().is_some()` before `Action::ClickPoint`.
- **Verification (Linux Host):** `cargo fmt --all -- --check` PASS, `cargo clippy --workspace --all-targets -- -D warnings` PASS (`No issues found`), `cargo test --workspace` PASS (`61 passed (9 suites, 0.64s)`, including `utf16_char_units`/pacing constant checks and `set_target_hwnd` same-vs-different `last_capture` preservation assertions).

### Step 6 Round-2 Windows Fixes (M4 / M5 — M6 PASSED)
M6 (`m6_paint_test.exe`) passed on Windows. Fixed the three exact Win32 issues surfaced by M4 and M5:
1. **Fix 1 — M4 Background focus theft (`uia_worker.rs`, `input_math.rs`, `backend.rs`, `examples/m4_bg_test.rs`):**
   - Added `is_win32_edit_class` (`Edit`, `RichEdit*`) and updated `set_value_on_mta_thread` to inspect `CurrentNativeWindowHandle` + `GetClassNameW` and update native Win32 `Edit`/`RichEdit*` controls directly via `SendMessageTimeoutW(ctrl_hwnd, WM_SETTEXT, ..., SMTO_ABORTIFHUNG, 2_000, ...)` (bypassing Windows' focus-stealing UIA `ValuePattern` proxy), keeping `ValuePattern::SetValue` for non-Win32/UWP/XAML/browser controls.
   - Added `describe_window_hwnd` (HWND, PID, class name, app, title) and printed both `fg_before` and `fg_after` details in `m4_bg_test.rs` whenever `fg_before != fg_after`.
   - Re-verified via grep that no `Mode::Background` path calls `SetForegroundWindow`, `SetFocus`, or `SendInput`.
2. **Fix 2 — M5 Win11 Notepad `VK_PACKET` clobbering (`input_math.rs`, `input_drive.rs`):**
   - Added `classify_char_input`, `VK_CHAR_PACING_MS = 5`, and `UNICODE_CHAR_PACING_MS = 25`.
   - Updated `type_text_chunked` to query target window `HKL` (`GetKeyboardLayout(GetWindowThreadProcessId(...))`) and emit hardware virtual-key events (`VkKeyScanExW` + `MapVirtualKeyExW(..., MAPVK_VK_TO_VSC, ...)`) for printable ASCII (`0x20..=0x7E`) requiring only shift state `0` or `1` (wrapping `VK_SHIFT` in the RAII `InputGuard` and tagging every `INPUT` with `OVR1D3_EXTRA_INFO`).
   - Kept `KEYEVENTF_UNICODE` strictly as fallback for non-ASCII / AltGr / unmappable chars with `25 ms` pacing, `5 ms` VK pacing, `50 ms` settle after `Ctrl+A`/`BackSpace`/`Ctrl+S`, 20-char chunk checks, and `\n`→`Shift+Enter`.
3. **Fix 3 — M5 hook race (`safety_state.rs`, `hooks.rs`, `input_drive.rs`, `backend.rs`, `src-tauri/src/lib.rs`, `examples/m5_drive_test.rs`):**
   - Confirmed `WH_KEYBOARD_LL` ignores `WM_KEYUP`/`WM_SYSKEYUP` (documented inline) and `SafetyState::on_key_event` never pauses on `VK_ESCAPE` or key-up.
   - Added `MOUSE_PAUSE_DEADZONE_PX = 8` with start/resume cursor anchor so tiny optical jitter and trailing `LeftUp` never falsely pause `Drive`.
   - Added `wait_until_start_keys_released()` (waits until physical `VK_RETURN` and all modifiers are up) and called it **before** `start_new_task(true)` in both `src-tauri` (on the spawned engine thread) and `m5_drive_test.rs`.
- **Verification (Linux Host):** `cargo fmt --all -- --check` PASS, `cargo clippy --workspace --all-targets -- -D warnings` PASS (`No issues found`), `cargo test --workspace` PASS (`63 passed (9 suites, 0.63s)` — added `ascii_vk_vs_unicode_classification_and_shift_raii_tracking` and `escape_and_key_up_never_pause_drive_mode`, plus updated `drive_mode_pauses_on_physical_input_only` for the 8 px deadzone). All Win32 API signatures verified directly against `windows-0.101.0` crate source (`HKL` lives inside `Win32::UI::Input::KeyboardAndMouse`).

---

## Step 7 — End-to-End Real Planner, Target Tracking, Live Orb HUD, History Log & 10-Task Benchmark (Spec M7)
**Status:** PASS on Linux host (`69/69` workspace tests, clippy/fmt/tsc/build green; Win32 dialog APIs verified directly against `windows-0.101.0` crate source). Windows MSVC CI build and live 10-task `m7_planner_bench.exe` run pending push & Windows run.

### Completed
- **Phase 1 — Real-World Target Window Tracking (`crates/windows-backend`):**
  - Added cross-platform helpers in `model.rs` (re-exported in `lib.rs`): `filter_external_hwnd`, `is_browser_app`, `window_matches_app_query`, and `target_closed_snapshot`.
  - Added `#[cfg(windows)]` `capture_foreground_external_hwnd`, `is_valid_window_hwnd`, and `resolve_active_dialog_hwnd` (`GetLastActivePopup`, `GW_ENABLEDPOPUP`, `IsWindowEnabled`, `GW_OWNER` chain, and `#32770` same-PID dialog detection — APIs verified directly against `windows-0.101.0` crate source).
  - Updated `WindowsBackend::observe()` and action resolvers so owned popup/modal dialogs (Save As, Confirm, Find) are transparently observed and acted upon without losing the owner HWND when the dialog closes.
  - Upgraded `perform_open_app` (200 ms poll up to 5 s, prefers matching new window -> any new eligible window -> matching existing window) and `perform_open_url` (200 ms poll up to 5 s switching to new/active/existing browser window).
  - Graceful target recovery: if the locked target window closes mid-task, `observe()` clears the closed handle and returns `target_closed_snapshot()` so the planner can recover via `list_windows` / `focus_window` / `open_app` instead of crashing or redirecting input to an unrelated window.
- **Phase 2 — Vision Switching, Failover & Prompt Reliability (`crates/planner`):**
  - Added `ProviderTarget::with_vision_model` and `model_for_turn(has_image)` so turns with `Turn::image.is_some()` route automatically to the selected `vision_model` (falling back to `planner_model` when unset) and surface the exact model used in `attempt_summary`.
  - Extended `MultiProviderPlanner` (`outline` and `next_action`) to fail over immediately from primary to backup on `ModelUnavailable` (404 / `limit: 0`) in addition to `RateLimited` and `Network` timeout (15 s primary timeout when backup exists), without duplicating executed actions.
  - Added `LAST RESULT:` highlight in `prompt.rs` (refactored via `TurnSections` to keep clippy clean; preserved across oldest-log trimming within the 6,000-token budget).
  - Added safe JSON argument normalization (`normalize_known_args`) for stringified integers/booleans and `null` optional click booleans while strictly keeping `TOOL_NAMES` validation and `Action`'s `deny_unknown_fields`.
- **Phase 3 — `Human::ask`, Live `OrbWindow` HUD, `last_external_hwnd` & On-Disk History (`src-tauri` + `src/`):**
  - Added `src-tauri/src/ask_channel.rs` (`AskManager` over `tokio::sync::oneshot`, 120 s default timeout, cancel-safe on Stop/Esc ×2) and wired `TauriHuman::ask`, `get_pending_ask`, `submit_ask_reply`, and `ovr1d3://ask` inline reply card inside `CommandBarWindow`.
  - Wired `last_external_hwnd` capture before showing/focusing `CommandBarWindow` / `SettingsWindow` (via tray, orb, or commands) and hid `CommandBarWindow` automatically before `Guide`/`Background`/`Drive` starts (restoring focus only in `Drive`/`Guide`, never in `Background`) so 0VR1D3 never steals focus or triggers `"covered"` hit-tests.
  - Wired live `OrbWindow` HUD states (`idle`, `thinking`, `waiting_approval`, `paused`, `done`, `failed`, `stopped`) with 1-line step caption, mode eyebrow, `observe Xms · llm Yms` pill, click-while-paused Resume/Stop actions, and immediate `"stopped by user"` reset on Stop.
  - Added `src-tauri/src/history.rs` persisting redacted summaries to `%LOCALAPPDATA%\0VR1D3\history.jsonl` (Windows) / `$XDG_DATA_HOME/0VR1D3/history.jsonl` (Linux) with `get_task_history` and `clear_task_history` Tauri commands and a read-only **Recent Runs** section in `SettingsWindow`.
  - Wired both `planner_model` and optional `vision_model` for primary & backup providers in `start_task`.
- **Phase 4 — 10-Task M7 Benchmark Runner & CI:**
  - Added `planner` + `tokio` under `[dev-dependencies]` in `crates/windows-backend/Cargo.toml` and created `crates/windows-backend/examples/m7_planner_bench.rs` covering 10 safe everyday Windows tasks (`--task N`, `--provider gemini|groq`, env var -> `SecretStore` key loading, live `/models` discovery, scoreboard vs. `>= 8/10` M7 gate).
  - Updated `.github/workflows/ci.yml` (`windows-build`) to upload `m7_planner_bench.exe` in `ovr1d3-windows-x86_64`.

### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (`No issues found`)
- `cargo test --workspace`: **PASS** (`69 passed (9 suites, 0.79s)`)
  - New tests (6):
    - `crates/planner/src/tests.rs`: `vision_model_routing_switches_only_when_image_is_present`, `multi_step_failover_on_model_unavailable_does_not_duplicate_actions`, `parse_action_normalizes_safe_quirks_and_last_result_is_highlighted`
    - `crates/windows-backend/src/model.rs`: `external_hwnd_filter_and_handoff_helpers`
    - `src-tauri/src/ask_channel.rs`: `ask_channel_delivers_answer_cancel_and_timeout`
    - `src-tauri/src/history.rs`: `history_store_redacts_secrets_passwords_and_blocked_windows`
- `npx tsc --noEmit`: **PASS** (`No errors found`)
- `npm run build`: **PASS** (`vite v8.4.6` built in `216ms`; `dist/assets/index-igg01y63.js 368.46 kB`)

### Open Issues / Next Milestone
- Windows MSVC compilation and live 10-task `m7_planner_bench.exe` testing (target: `>= 8 / 10` everyday tasks passing) plus verifying `ovr1d3.exe` live orb HUD, `ask_user`, and `history.jsonl` await push + CI artifact run on Windows.
- Next milestone after Step 7 passes on Windows: **Step 8** — Push-to-talk (Groq Whisper + Gemini fallback) & Windows TTS.

### Step 7 Windows Bug Fixes (M7 `m7.log` + Gmail Compose Follow-Up)
First Windows M7 run scored `4/10` (with real WhatsApp navigation working) and surfaced 5 exact root causes fixed here:
1. **Fix 1 — Eliminated AFK false-alarm `[PAUSED]` (`safety_state.rs`, `hooks.rs`, `input_drive.rs`, `backend.rs`, `lib.rs`):**
   - Initialized mouse anchor from `GetCursorPos()` on `start_new_task(true)` and `resume()` (never `(0, 0)`).
   - Synced anchor + last cursor on injected `WM_MOUSEMOVE` / `LeftDown` / `LeftUp` so post-`SendInput` OS `WM_MOUSEMOVE` events never measure a fake jump back to the old anchor.
   - Added a `350 ms` `WM_MOUSEMOVE` grace window (`MOUSE_MOVE_GRACE_MS = 350`) after `open_app`, `open_url`, `focus_window`, `move_mouse_smooth`, `click_at`, and `scroll_wheel` (still honoring `Esc ×2`, button clicks, wheel, and non-`Esc` keys immediately).
   - Ignored zero-delta `WM_MOUSEMOVE` events and required cumulative physical movement `> 36 px` within a `300 ms` sliding window (`MOUSE_MOVE_PAUSE_THRESHOLD_PX = 36`, `MOUSE_MOVE_WINDOW_MS = 300`).
   - Ignored `VK_PACKET` (`0xE7`) in `WH_KEYBOARD_LL` and `SafetyState`, added `WM_MOUSEHWHEEL` + exact button/wheel message codes, confirmed zero untagged `SendInput`/`keybd_event`/`mouse_event` calls anywhere, and recorded lock-free diagnostic pause triggers (`mouse_move dx=.. dy=.. cum=..px`, `mouse_btn msg=0x..`, `key vk=0x..`) logged whenever `[PAUSED]` fires.
2. **Fix 2 — Provider circuit breaker, fast text routing & HTTP 5xx / `Retry-After` (`crates/planner`, `src-tauri`, `src/`):**
   - Classified HTTP `500/502/503/504/529` as `ConnectorError::ServiceUnavailable` failover errors.
   - Added shared per-`(provider, model)` `CircuitBreaker` (`90s` default cooldown, or parsed `Retry-After` capped at `300s`) skipping cooling-down targets in `0 ms`, and dropped `PRIMARY_TIMEOUT_WITH_BACKUP` to `8s` when another healthy candidate remains (`30s` on last/only candidate).
   - Added dynamic live multi-model fallback chains per provider (`with_fallback_models`, up to 4 per provider, zero hard-coded IDs) and `prefer_fastest_text` (default ON when Groq + Gemini are both configured: Groq first for text turns, Gemini first for vision turns) with a toggle in `SettingsWindow.tsx`.
   - Added `parse_retry_after_duration` parsing numeric/float `Retry-After` headers and `"try again in X.Xs"` / `"Xms"` error phrases, sleeping (checking cancel every `100 ms`) and retrying once when all candidates are rate-limited with `<= 5s`.
3. **Fix 3 — Vision-safe fallback (`crates/planner` — Task 9 crash):**
   - Tracked `supports_vision` on `ProviderTarget` (inferred from live `ModelInfo` or model ID), routed `turn.image.is_some()` turns across all `supports_vision == true` candidates first, and added defense-in-depth in `OpenAiCompatBackend` (and `GeminiBackend`) so text-only models always receive plain string content with `SCREENSHOT_OMITTED_NOTE` (never multimodal arrays).
4. **Fix 4 — Tasks 4, 8, and 10 reliability (`uia_worker.rs`, `model.rs`, `backend.rs`, `examples/m7_planner_bench.rs`):**
   - Strengthened `focus_hwnd` using safe Win32 activation (`AllowSetForegroundWindow` + RAII `AttachThreadInput` + `BringWindowToTop` + `ShowWindow` + `SetForegroundWindow` + non-topmost `SetWindowPos` toggle fallback + `500 ms` foreground confirmation poll; zero untagged input) and returned `focused window {n}: {title} ({app})`.
   - Added `is_url_handoff_ready` and waited up to `4s` after `open_url` launches/switches to a browser window so the planner sees updated titles like `"Example Domain"` immediately.
   - Pre-locked Task 4 (`DryRun`) onto an open non-blocked window (preferring/launching Notepad), added `flush_stdin_buffer()` (`FlushConsoleInputBuffer` via `Win32_System_Console`) before CLI approval/ask/resume prompts, and passed live `Vec<ModelInfo>` fallback chains + cancel callback in `m7_planner_bench.rs`.
   - Fixed a proactive `#[cfg(windows)]` borrow-move catch in `m7_planner_bench.rs` (`models.clone()` inside `models.iter()` loop).

#### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (`No issues found`)
- `cargo test --workspace`: **PASS** (`75 passed (9 suites, 0.79s)`)
  - Added 6 unit tests: 3 in `safety_state.rs` (injected move anchor update & zero-delta ignore, 36px/300ms sliding window, 350ms grace window preserving clicks/keys/`Esc ×2`, pause reason diagnostics) + 3 in `planner/src/tests.rs` (HTTP 500/502/503/504/529 + circuit breaker cooldown skip, short `Retry-After` parser + single retry, fast text routing + vision-safe string fallback) + URL handoff assertions in `model.rs`.
- `npx tsc --noEmit`: **PASS** (`No errors found`)
- `npm run build`: **PASS** (`vite v8.4.6` built in `214ms`; `dist/assets/index-CC8SPUZw.js 369.03 kB`)

### Step 7 Round-3 Fixes (M7 v2 Pool, Groq Recovery & Gmail UIA)
M7 v2 reached `6/10` (`1.6s–8.5s` per task). Fixed the remaining quota, Groq HTTP 400, browser UIA truncation/double-click, DryRun, and `open_url` grace-window issues (**NVIDIA NIM pulled forward from Step 10**):
1. **Fix 1 — Bulletproof 3-Provider Free Quota Pool (`crates/planner`, `crates/windows-backend`, `src-tauri`, `src/`):**
   - Added `Provider::NvidiaNim` (`nvidia_nim`, base URL `https://integrate.api.nvidia.com/v1`, Credential Manager target `0VR1D3/nvidia_nim`, `NVIDIA_API_KEY` env fallback in `m7_planner_bench.rs` and `smoke.rs`), reusing `OpenAiCompatBackend` with live `/models` filtering (excludes embed/rerank/guard/audio/diffusion; flags `vl`/`vlm`/`vision`/`multimodal`), wired into `SettingsWindow` (Save/Test/Refresh/dropdowns) and `MultiProviderPlanner`'s automatic failover pool via `with_extra_backups`.
   - Classified NIM HTTP `404` / `403` on `/chat/completions` as `ModelUnavailable` (permanently disabled for the session via `CircuitBreaker::disable_permanently`) while keeping `/models` `403` as `InvalidKey`. Kept `8s` timeout + circuit breaker when backup targets exist.
   - Raised `m7_planner_bench.rs` live probe cap from `5` to `15` (immediately disabling `ModelUnavailable` models and long-cooling daily quota hits) and raised `MAX_FALLBACK_MODELS_PER_PROVIDER` from `4` to `10` so `gemini-3.8-flash`, `gemini-3.6-flash`, `gemini-3.5-flash`, and `gemini-3.5-flash-lite` stay active in the pool.
   - Added `is_daily_quota_error` (`requests per day` / `Retry-After > 10 min`) and `CircuitBreaker::trip_long` (`DAILY_QUOTA_COOLDOWN = 3,600s`).
   - Excluded `allam-*` from Groq's live model list; mapped HTTP `400` `"tool calling" is not supported` / `does not support tools` on any provider to `ModelUnavailable` (permanent session disable); mapped HTTP `400` `Tool call validation failed` / `not in request.tools` to retryable `ConnectorError::MalformedToolCall` (failover without poisoning the model, plus single retry if no backup exists).
   - Raised `SHORT_RETRY_MAX` from `5s` to `10s` so short all-target TPM cooldowns wait checking `cancel` every `100 ms` and retry instead of crashing.
   - Compacted `SYSTEM_PROMPT` and all 14 `tool_specs()` descriptions so full system + tool schema overhead dropped from `1,276` tokens to `< 1,000` tokens (keeping turns well under ~1,400 tokens on Groq 8,000 TPM).
2. **Fix 2 — Gmail Compose Loop & Random Clicks (`crates/windows-backend`, `crates/planner`):**
   - Lowered `MAX_WALK_NODES` to `600`, stopped early-breaking at 120 elements during BFS, cached `UIA_AriaRolePropertyId`, `UIA_LocalizedControlTypePropertyId`, and `UIA_HasKeyboardFocusPropertyId` (verified against `windows-0.101.0`), and added cross-platform `select_prioritized_elements` (Tier 1: dialog/popup/menu/`role=dialog` & focused element/container; Tier 2: interactive inputs & buttons; Tier 3: chrome/text/rows with `MAX_REPETITIVE_ROWS = 20`).
   - Added `visible_client_rect` (`GetClientRect` + `ClientToScreen` intersected with virtual desktop) and `clip_element_to_viewport` dropping `w <= 2 || h <= 2` or off-center elements. Added visible-window bounds checks in `input_drive::click_at`, `perform_drive_element_click`, and `perform_click_point` plus `point_belongs_to_window` hit-testing.
   - Updated `perform_click`: after UIA `Invoke`/`Toggle`/`SelectionItem`/`ExpandCollapse` succeeds, waits up to `900 ms` (polling every `150 ms`) for UIA tree OR `GetFocusedElement` change before returning `Outcome::NoChange`; never fires both UIA Invoke and a second `SendInput` click.
   - Added concise loop-awareness guidance to `SYSTEM_PROMPT`.
3. **Fix 3 — Task 4 (`DryRun`) & Task 8 (`open_url`) Grace Window:**
   - Excluded `ask_user` from `tool_specs_for_mode(Mode::DryRun)` and added the direct-action `DryRun` instruction in `prompt.rs`.
   - Updated `m7_planner_bench.rs` Task 4 to dismiss any lingering popup/menu (`Popup`/`Pop-up`) via tagged `Escape` and focus Notepad cleanly.
   - Added `POST_LAUNCH_MOUSE_GRACE_MS = 1_000` (`mark_launch_mouse_grace`) with `reanchor_on_grace_exit` on `open_app`, `open_url`, and `focus_window` while keeping physical `Esc ×2`, clicks, wheel, and key presses instant with zero grace delay.

#### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (`No issues found`)
- `cargo test --workspace`: **PASS** (`82 passed (9 suites, 0.80s)`)
  - New tests (7): `nvidia_nim_model_filtering_vision_flagging_and_404_403_model_unavailable`, `groq_allam_exclusion_tool_unsupported_disable_and_malformed_tool_failover`, `short_all_target_cooldown_waits_and_daily_quota_sidelines_long`, `dry_run_excludes_ask_user_and_prompt_overhead_stays_compact` (`planner`), `priority_tiered_selection_preserves_dialog_after_200_inbox_rows`, `viewport_clipping_drops_offscreen_and_tiny_elements` (`windows-backend/model.rs`), and `post_launch_grace_window_is_1000ms_and_reanchors_while_clicks_and_esc_stay_instant` (`windows-backend/safety_state.rs`).
- `npx tsc --noEmit`: **PASS** (`No errors found`)
- `npm run build`: **PASS** (`vite v8.4.6` built in `225ms`; `dist/assets/index-DMkT3ulm.js 369.07 kB`)

### Step 7 Round-4 Fixes (Gmail Approval Loop, WGC Hang, Calculator/Groq/Settings & Smart Model Suggester)
Fixed all 5 bugs surfaced by real Gmail + M7 v3 testing and added a zero-hard-coded-IDs quota-aware **Smart Model Suggester & Router**:
1. **Fix 1 — Gmail Approval -> Pause infinite loop (`src-tauri`, `crates/windows-backend`):**
   - Added `SafetyState::set_drive_active(bool)` and `SafetyState::resume_for_handoff` / `resume_for_handoff_with_cursor` (`HANDOFF_MOUSE_GRACE_MS = 400`).
   - Added `wait_release_for_handoff()` (`VK_LBUTTON`, `VK_RBUTTON`, `VK_MBUTTON`, and modifiers, max 500 ms) in `input_drive.rs` / `backend.rs`.
   - Wrapped `WindowsBackend` in `TrackingBackend` inside `src-tauri/src/lib.rs` so `TauriHuman::approve`, `ask`, and `wait_while_paused` always know the live locked `target_hwnd`.
   - `approve(...)` and `ask(...)` immediately disarm `set_drive_active(false)` before showing 0VR1D3's UI while keeping physical click recording live for approval verification. After approval/ask/resume: close/hide modal -> wait up to 500 ms for release -> restore foreground focus to locked `target_hwnd` -> re-anchor cursor, clear `paused = false`, start 400 ms grace -> re-arm `drive_active`.
   - All `exec-core` safety checks (`retarget` and `check_after_reread`) remain untouched.
2. **Fix 2 — Task 9 `screenshot` freeze (`crates/windows-backend`):**
   - Added `Win32_Storage_Xps` feature in `crates/windows-backend/Cargo.toml` (all GDI/`PrintWindow`/`RedrawWindow`/`VK_*` signatures verified directly against `windows-0.101.0` source).
   - Updated `wgc_capture.rs` with a 1.2s `RedrawWindow(RDW_INVALIDATE | RDW_UPDATENOW)` nudge for idle/static Win11 24H2+ windows, clean session/pool/D3D11 drop before 2.5s timeout, hard `< 3s` outer timeout, and `PrintWindow(PW_RENDERFULLCONTENT)` single-window fallback with identical `CaptureMeta` scaling (`<= 1280 px` PNG).
   - Added `TracingBackend` and `TracingPlanner` in `m7_planner_bench.rs` with immediate stdout/stderr flushing around every step, `observe()`, `perform()`, and LLM call.
3. **Fix 3 — Calculator loop, `press_keys` misuse, Groq 400s, Settings race & `Esc` alias:**
   - `crates/windows-backend/src/model.rs` & `uia_worker.rs`: promoted non-empty `text`/`status` readouts (e.g. Calculator `"Display is 1"`) to **Tier 2** alongside interactive controls, added `treeitem` to `is_repetitive_row_role`, and capped repetitive rows **per container** (`container_id`, max 20).
   - `crates/exec-core/src/policy.rs`: added `normalize_key_chord` mapping `"esc"`→`"escape"`, `"return"`→`"enter"`, `"pgup"`→`"pageup"`, `"pgdn"`→`"pagedown"`, `"del"`→`"delete"` (preserving `Verdict::Ask` on `delete`/`del`).
   - `crates/planner/src/prompt.rs` & `connector.rs`: tightened `press_keys` description, rejected sentence/overlong `press_keys` payloads in `parse_action` with a single automatic retry reminding the model to use `set_text`, and added `"If a newly opened app has very few controls yet, call wait_for instead of ask_user."` to `SYSTEM_PROMPT`.
   - `crates/planner/src/providers.rs`: widened HTTP 400 `MalformedToolCall` classification to catch `tool_use_failed`, `Tool choice is required`, `did not call a tool`, `Tool call validation failed`, and `not in request.tools`, demoting reliability and failing over cleanly.
   - `crates/windows-backend/src/backend.rs`: `perform_open_app` now polls up to 1.5s (every 150 ms, cancel-checked) via `wait_for_window_controls` until at least 3 visible interactive UIA controls mount.
4. **Fix 4 — Quota-Aware `ModelSuggester` & Smart Router (`crates/planner`, `src-tauri`, `src/`, `m7_planner_bench.rs`):**
   - Added `crates/planner/src/quota.rs` parsing Groq/OpenAI rate-limit headers (`x-ratelimit-*`, `retry-after`, Go-style durations) on every HTTP response, persisting non-secret `ModelHealth` (`ewma_latency_ms`, `tool_success_ewma`, `daily_exhausted_until_epoch_secs`, `paid_only`, `supports_tools`, `supports_vision`) to `%LOCALAPPDATA%\0VR1D3\model_stats.json` (XDG on Linux), pre-emptively skipping low-headroom/exhausted models before 429, scoring dense (`>= 1,500` est. tokens) turns toward high-TPM providers (Gemini/NVIDIA NIM), interleaving across providers, enforcing `8s` / `15s` max vision timeouts, and exposing `suggest_best_models` + `targets_from_suggestion`.
   - Wired `set_smart_auto`, `suggest_best_models`, and `apply_model_suggestion` Tauri commands + **Smart Auto (recommended)** toggle and **Suggest Best Models** card with latency/headroom badges & one-click apply in `SettingsWindow.tsx`.
   - Wired `m7_planner_bench.rs` to use `suggest_best_models` + `targets_from_suggestion` + `MultiProviderPlanner` across Gemini + Groq + NVIDIA NIM.

#### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS** (exit 0)
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (`No issues found`)
- `cargo test --workspace`: **PASS** (`89 passed (9 suites, 0.81s)` — +7 new tests: `exec-core` `press_keys_normalizes_aliases_and_keeps_delete_asking`; `windows-backend` `disarmed_drive_suppresses_pause_while_recording_physical_approval_clicks` & `priority_tier_preserves_calculator_display_readout_above_rows`; `planner` `groq_rate_limit_headers_parsed_and_preemptively_skip_before_429`, `tool_choice_required_400_fails_over_and_demotes_reliability`, `press_keys_rejects_sentences_and_prompts_correction_to_set_text`, `model_suggester_skips_daily_exhausted_helium_and_routes_dense_and_vision`)
- `npx tsc --noEmit`: **PASS** (`No errors found`)
- `npm run build`: **PASS** (`vite v8.4.6` built in `215ms`; `dist/assets/index-CW5kRPID.js 373.00 kB`)
- All new `#[cfg(windows)]` APIs verified directly against `windows-0.101.0` crate source; Windows MSVC CI build and physical Gmail/M7 v4 re-test pending push.

### Step 7 Round-5 Fixes (M7 v4 7/10 → Settings Scroll, Gmail `set_text`, Win11 Foreground Lock, `ovr1d3.exe` Self-Block, `TextPattern` & UI Test Suite)
Fixed all 6 concrete bugs surfaced by M7 v4 (`7/10`) and real Gmail Compose testing, plus added automated frontend UI pre-testing wired into CI:
1. **Fix 1 — Settings UI scroll & multi-window layout audit (`src/`, `src-tauri/`):**
   - Removed global `overflow: hidden` from `html, body, #root` in `src/index.css` and scoped it strictly to `data-window="orb"` (set in `src/App.tsx`). Added `.matte-scroll` dark scrollbar styling (`scrollbar-gutter: stable`, `#27272a` thumb on `#0f0f11` track).
   - Wrapped `SettingsWindow` in `<div data-testid="settings-scroll-container" className="matte-scroll h-screen w-screen overflow-y-auto overflow-x-hidden bg-[#0F0F11]">` with all 4 sections from `interface.md` §7 (`Providers & API Keys` incl. Smart Auto/Suggest Best Models, `Voice & Hotkeys` Step 8 preview, `Safety & Blocked Apps` incl. `ovr1d3.exe`, and `Recipes & History`). Verified `SettingsWindow` in `src-tauri/src/lib.rs` has `resizable: true` and `min_inner_size(640.0, 480.0)`.
   - Made `CommandBarWindow` execution/error drawers scrollable (`max-h-48 overflow-y-auto`, `break-words`) so long errors never clip input/Stop/Resume; made `ApprovalCardWindow` flex-col with a scrollable details inset (`max-h-40 overflow-y-auto`, `break-words`) so `Cancel (Esc)` and `Approve Action` stay permanently visible; kept `VoiceOrb` strictly `overflow-hidden`.
2. **Fix 2 — Gmail Compose `set_text` & Chromium hit-test (`crates/windows-backend`, `crates/exec-core`):**
   - Added pure helpers in `model.rs`: `should_prefer_drive_typing_for_set_text`, `classify_drive_typing_outcome`, `value_readback_matches`, and `evaluate_hit_test`.
   - For browser processes (`chrome.exe`, `brave.exe`, `msedge.exe`, `firefox.exe`, etc.) in `Mode::Drive`, `perform_set_text` skips `ValuePattern::SetValue`, ensures `force_foreground`, clicks element center, waits 60 ms, sends `Ctrl+A` (50 ms settle), `BackSpace` (40 ms settle), types via tagged VK/Unicode typer (`replace_text_in_browser_via_drive`), and returns `Outcome::Done("typed into focused control")` (no false `NoChange`).
   - For non-browser native apps in `Mode::Drive`, reads back value (`read_value` via `ValuePattern`/`TextPattern`) after `ValuePattern`/`WM_SETTEXT`; if unchanged, falls through immediately in the same step to real click + `Ctrl+A` + `BackSpace` + typing. `Mode::Background` stays strictly UIA-only.
   - Updated `hit_test_on_mta_thread` to reject foreign-process windows via `WindowFromPoint` + `GetAncestor(GA_ROOT)`, while allowing same-window targets, descendants, ancestors, and overlapping rects (fixing Chromium nested ARIA `combobox`/`edit`/`text` false-positive `"covered"` rejections).
   - Updated `exec_core::engine::run` to emit failure/skip/block/refusal reasons via `human.notify(...)` and include the exact last reason in `TaskResult::Failed("three failures in a row: ...")`.
3. **Fix 3 — Reliable Win11 foreground activation (`crates/windows-backend`, `src-tauri`, `m7_planner_bench.rs`):**
   - Implemented `force_foreground(target_hwnd)` with `IsIconic` -> `ShowWindow(SW_RESTORE)`, **hung-window safety guard** (`!IsHungAppWindow(fg)` / `!IsHungAppWindow(hwnd)` before `AttachThreadInput`), RAII `AttachThreadGuard` immediate detach, `BringWindowToTop`, `SetForegroundWindow`, and 400 ms verification polling (25 ms interval). Verified every signature directly against `windows-0.101.0` source.
   - Wired `force_foreground` into `focus_hwnd`, `ensure_foreground_target` (one automatic retry with mouse grace before failing `Drive` `Click`/`SetText`/`ClickPoint`/`PressKeys`), `src-tauri` `restore_target_focus_after_ui`, and `m7_planner_bench.rs` post-approval/post-resume handoffs (`wait_release_for_handoff` -> `force_foreground` -> `resume_for_handoff`).
4. **Fix 4 — Unconditional `ovr1d3.exe` self-block (`crates/exec-core`, `crates/windows-backend`):**
   - Added `"ovr1d3.exe"` to `exec_core::policy::Config::default().blocked_apps`.
   - Added `is_own_window_process` and `filter_external_window` matching either `pid == own_pid` or `app.eq_ignore_ascii_case("ovr1d3.exe")`.
   - Excluded `own_window == true` windows from `enumerate_windows` (`list_windows`), `capture_foreground_external_hwnd`, `pick_target_hwnd`, and `m7_planner_bench.rs` pre-targeting so neither `ovr1d3.exe` nor `m7_planner_bench.exe` can list, target, or click any 0VR1D3 window.
5. **Fix 5 — UIA `TextPattern` fallback, M7 Tasks 2–4 polish & smarter text-vs-vision ranking (`crates/windows-backend`, `crates/planner`, `m7_planner_bench.rs`):**
   - Added `should_query_text_pattern` and `read_element_text_pattern` (`IUIAutomationTextPattern::DocumentRange().GetText(200)`) in `observe_on_mta_thread` for non-password `document` and `edit` elements when `ValuePattern` is absent/empty (strictly skipped when `is_password || password_unknown`).
   - Clarified M7 Task 2 goal (leave Notepad open without saving/closing and finish once text appears); ensured Task 3 (`Guide`) launches/pre-locks Notepad so it never sees blocked `windowsterminal.exe`; kept Task 4 (`DryRun`) strictly off blocked windows and `ovr1d3.exe`.
   - Updated `QuotaTracker::score_candidate`, `groq_model_rank`, and `nvidia_model_rank` so heavy VL models (`nemotron-*-vl-*`) prioritize **vision** turns (`has_image == true`), while plain/dense **text** turns rank `groq/openai/gpt-oss-120b` and `gemini-*-flash-lite` ahead of heavy VL models and `groq/openai/gpt-oss-20b`.
6. **Fix 6 — Automated pre-testing (`vitest` + `@testing-library/react` + `jsdom`) & CI wiring (`.github/workflows/ci.yml`):**
   - Installed `vitest`, `@testing-library/react`, `@testing-library/jest-dom`, and `jsdom` via `npm install -D` (`0 vulnerabilities`, locked `package-lock.json`, no `--legacy-peer-deps`).
   - Added `vitest.config.ts`, `src/test/setup.ts`, `src/test/ui.test.tsx`, `"test": "vitest run"` in `package.json`, and `npm test` in both `linux-check` and `windows-build` CI jobs.
   - Added 7 new Rust unit tests across `exec-core` (2), `windows-backend` (4), and `planner` (1) plus 3 frontend UI layout/scroll/safety tests in Vitest.

#### Verification Summary (Linux Host — Fedora 45)
- `cargo fmt --all -- --check`: **PASS**
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (`0` warnings)
- `cargo test --workspace`: **PASS** (**96 passed; 0 failed** — `exec-core`: 17, `ovr1d3_lib`: 2, `planner`: 36, `windows-backend`: 41, doc-tests: 0)
- `npx tsc --noEmit`: **PASS**
- `npm test`: **PASS** (**3 passed; 0 failed**, Vitest v5.1.2, 719ms)
- `npm run build`: **PASS** (`vite v8.4.6` built in 222ms; `dist/assets/index-Df0qpv48.js 376.25 kB`)
- All Win32 APIs (`IsHungAppWindow`, `AttachThreadInput`, `BringWindowToTop`, `ShowWindow`, `GetAncestor`, `UIA_TextPatternId`, `IUIAutomationTextPattern`, `DocumentRange`, `GetText`, etc.) verified directly against unpacked `windows-0.101.0` crate source; Windows MSVC CI build and physical Gmail/M7 re-test pending push.

---
trigger: always_on
description: "Session startup, Linux-to-Windows cross-check workflow, spec-before-code discipline, milestone gates, skill routing, and verification requirements."
---

# Workflow, Skills & Verification Rules

## 1. Session Startup & Linux-Host Reality
1. Read `docs/PROGRESS.md` and the spec for the current milestone before editing any code.
2. **Host Environment:** Development runs on **Linux**; the target app is **Windows (`x86_64-pc-windows-msvc`)**.
   - `crates/exec-core`, `crates/planner`, and `src/` (React/TS) build and test natively on Linux.
   - `crates/windows-backend` and `src-tauri` Win32 code MUST be cross-checked on Linux using `cargo xwin check --target x86_64-pc-windows-msvc` (or `cargo check --target x86_64-pc-windows-gnu` if configured) AND verified via GitHub Actions (`windows-latest`).
   - Never claim a Windows runtime test (UIA, hooks, SendInput, DPI overlay) passed unless the user ran the CI-built Windows binary and reported the output.
3. Read only the files needed for the current milestone to conserve context and token quota. Avoid swarms; use sub-agents only for focused reviews.

## 2. Spec-Before-Code
- For execution, follow `docs/specs/execution.md`.
- For UI, follow `docs/specs/interface.md` (use a clean static/minimal SVG+CSS orb first; defer complex animations).
- Before implementing `connector`, `voice`, `recipes`, or `installer`, write a concise spec in `docs/specs/<name>.md` and get user sign-off before coding.
- Never invent APIs, crates, or Win32 signatures—verify against official docs or crate source before writing code.

## 3. Authorized Skills & Tools Only (Install in Step 1)
Install these 4 authorized tools/skills at project level during Step 1 and record versions/commits in `docs/PROGRESS.md`:
- **Token hygiene (`rtk`):** Install Linux release, run `rtk init --agent antigravity`, and verify `.agents/rules/antigravity-rtk-rules.md` starts with valid `trigger: always_on` YAML frontmatter.
- **Planning & TDD (`superpowers`):** `agy plugin install https://github.com/obra/superpowers`
- **UI implementation (`frontend-design`):** `npx skills add anthropics/skills --skill frontend-design -a antigravity`
- **Security review (`rust-review`):** Copy `rust-review` from `github.com/trailofbits/skills` into `.agents/skills/` (invoke at Step 5 and Step 9).
- Also install `cargo-xwin` (for Linux -> Windows MSVC cross-checking) and `cargo-audit --locked`.
- Never install additional skills, plugins, or MCP servers without explicit user approval.

## 4. Zero-Mock & Verification Gate
No mocks, stubs, or simulated success in production code (fakes belong strictly in `#[cfg(test)]`). Never weaken or delete a test to make it pass.

A milestone is **NOT complete** until every applicable command passes with zero errors and you display the actual output:
1. `cargo fmt --all -- --check`
2. `cargo clippy -p exec-core -p planner --all-targets -- -D warnings` (and `cargo xwin clippy --workspace --target x86_64-pc-windows-msvc -- -D warnings` once Windows crates exist)
3. `cargo test -p exec-core -p planner`
4. `npx tsc --noEmit` and `npm run build` (whenever `src/` changes)

## 5. End-of-Milestone Stop Rule
Work strictly **one milestone per session**. Once all gates pass:
1. Commit changes cleanly to git (never commit secrets or binaries).
2. Update `docs/PROGRESS.md` (completed items, exact verification output summary, next milestone, open issues).
3. Stop and wait for the user to review (and test the Windows CI artifact when a Windows milestone finishes).
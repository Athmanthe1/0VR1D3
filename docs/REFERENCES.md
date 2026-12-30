# 0VR1D3 Research & Engineering References

Papers, repositories, and official documentation informing 0VR1D3's architecture, latency optimizations, safety model, and planned milestones.

## Desktop & GUI Agent Architecture

- **Microsoft UFO²** — *UFO²: The Desktop AgentOS* (arXiv:2504.14603, [`github.com/microsoft/UFO`](https://github.com/microsoft/UFO))
  - UI Automation-first desktop control hybrid architecture and planned speculative multi-action batching (up to 51% fewer LLM calls).
- **A11y-Compressor** — *Enhancing the Efficiency of GUI Agent Observations through Visual Context Reconstruction and Redundancy Reduction* (ACL 2026 SRW, [`aclanthology.org/2026.acl-srw.50.pdf`](https://aclanthology.org/2026.acl-srw.50.pdf))
  - Accessibility-tree compression principles applied in `crates/windows-backend` and `crates/planner/src/prompt.rs`: modal/menu prioritization, dropping unnamed/valueless wrapper nodes, and deduplicating consecutive static text.
- **EchoPath** — *Execution-Level Replayable Memory for GUI Agents* (arXiv:2609.16635)
  - Planned Step 10 self-checking recipes (>90% token reduction, ~60% faster execution on repeated workflows).
- **DeltaReplay** — *Task-Relative Memory Reuse for Mobile GUI Agents* (arXiv:2610.11707)
  - Planned Step 10 three-route replay / re-ground / discard memory reuse strategy.
- **Speculative Actions** — *A Lossless Framework for Faster Agentic Systems* (arXiv:2510.04371)
  - Planned latency-hiding techniques for multi-step execution.

## Visual Observation & Pruning (Step 6)

- **AQuaUI** (OpenReview `CCxeiUyz2y`) & **GUIPruner** (arXiv:2602.23235)
  - Visual token reduction and screenshot diffing principles planned for `Windows Graphics Capture` (`screenshot` / `click_point`) in Step 6.

## Safety & Prompt-Injection Threat Model

- **VPI-Bench** (arXiv:2506.02456)
  - Visual/GUI prompt-injection threat model informing 0VR1D3's hostile-screen assumption and Step 9 safety audit.
- **CaMeL** (arXiv:2606.26479)
  - Deterministic capability/policy separation principle mirrored in `crates/exec-core/src/policy.rs` (untrusted UI data never alters control permissions or safety verdicts).

## Open-Source & Platform Engineering References

- **Freefall** ([`github.com/walidboulanouar/freefall`](https://github.com/walidboulanouar/freefall), MIT License)
  - Reference desktop agent architecture; any reused code must retain its MIT copyright notice. *(Never copy code from unlicensed repositories such as `BUADive`.)*
- **Tauri v2 `WebviewWindowBuilder` Documentation** ([`docs.rs/tauri/latest/tauri/webview/struct.WebviewWindowBuilder.html`](https://docs.rs/tauri/latest/tauri/webview/struct.WebviewWindowBuilder.html))
  - Documents the Windows WebView2 deadlock when calling `WebviewWindowBuilder::build()` inside synchronous commands or main-thread event handlers; fixed by using `async fn` commands and `tauri::async_runtime::spawn` for tray events.

## 2026 Latency, Caching & UIA References (Step 5 Phase 0)

- **Microsoft Learn — `IUIAutomationCacheRequest` & UIA Caching** ([`learn.microsoft.com/en-us/windows/win32/winauto/uiauto-cachingforclients`](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-cachingforclients))
  - Batch-fetches `Name`, `ControlType`, `BoundingRectangle`, `IsEnabled`, `IsPassword`, `IsOffscreen`, `RuntimeId`, and `Value` pattern properties via `CreateCacheRequest` + `FindAllBuildCache` / `BuildUpdatedCache` to minimize cross-process COM RPC round-trips in `observe()`.
- **Observation Reduction for GUI Agents** (arXiv:2605.29397)
  - Supports pruning redundant accessibility-tree payloads and filtering tool schemas to the active execution mode so agents avoid wasted LLM round-trips and excess context tokens.
- **Anticipatory Action-Trees / AgenticCache** (arXiv:2607.28399)
  - Predictive caching and action-tree pre-resolution concepts informing future latency reduction beyond Step 5.
- **MobileExplorer** (arXiv:2605.26546)
  - Efficient UI exploration and minimal-step grounding strategies motivating mode-aware tool exposure and faster observation cycles.
- **BlinkAgent** (arXiv:2612.26032)
  - Low-latency desktop/GUI agent execution design reinforcing tight per-attempt timeouts, transparent timing telemetry, and fast fallback to low-latency backup providers.

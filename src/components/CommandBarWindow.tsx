import { type FormEvent, useEffect, useRef, useState } from "react";
import {
  type AppConfigSnapshot,
  type AskPayload,
  MODE_OPTIONS,
  type Mode,
  type TaskUpdate,
  formatError,
  ipc,
} from "../lib/ipc";

type DrawerState =
  | { kind: "idle" }
  | { kind: "task"; update: TaskUpdate }
  | { kind: "error"; text: string; needsSettings?: boolean };

function isActiveStatus(status: TaskUpdate["status"]): boolean {
  return (
    status === "thinking" ||
    status === "waiting_approval" ||
    status === "paused"
  );
}

export function CommandBarWindow() {
  const [config, setConfig] = useState<AppConfigSnapshot | null>(null);
  const [prompt, setPrompt] = useState("");
  const [drawer, setDrawer] = useState<DrawerState>({ kind: "idle" });
  const [ask, setAsk] = useState<AskPayload | null>(null);
  const [askReply, setAskReply] = useState("");
  const [askRemaining, setAskRemaining] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const askInputRef = useRef<HTMLInputElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);

  const isRunning = drawer.kind === "task" && isActiveStatus(drawer.update.status);

  useEffect(() => {
    inputRef.current?.focus();
    let mounted = true;
    void ipc.getAppState().then((snap) => {
      if (mounted) setConfig(snap);
    });
    void ipc.getPendingAsk().then((pending) => {
      if (mounted && pending) {
        setAsk(pending);
        setAskReply("");
        setAskRemaining(pending.timeout_secs);
      }
    });
    const unlistenState = ipc.onStateChange((snap) => {
      if (mounted) setConfig(snap);
    });
    const unlistenTask = ipc.onTaskUpdate((update) => {
      if (mounted) {
        setDrawer({ kind: "task", update });
      }
    });
    const unlistenAsk = ipc.onAskRequest((payload) => {
      if (!mounted) return;
      setAsk(payload);
      setAskReply("");
      setAskRemaining(payload?.timeout_secs ?? 0);
    });
    return () => {
      mounted = false;
      void unlistenState.then((u) => u());
      void unlistenTask.then((u) => u());
      void unlistenAsk.then((u) => u());
    };
  }, []);

  useEffect(() => {
    if (!ask) return;
    askInputRef.current?.focus();
    const timer = window.setInterval(() => {
      setAskRemaining((prev) => (prev > 0 ? prev - 1 : 0));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [ask]);

  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") {
        e.preventDefault();
        if (ask) {
          void ipc.submitAskReply(ask.token, null);
          setAsk(null);
        } else if (isRunning) {
          void ipc.stopTask();
        } else {
          void ipc.closeCommandBar();
        }
      }
    }
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [ask, isRunning]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const height = Math.ceil(el.getBoundingClientRect().height) + 8;
    void ipc.resizeCommandBar(height);
  }, [drawer, ask]);

  const activeMode: Mode = config?.mode ?? "DryRun";
  const activeProvider = config?.active_provider ?? "gemini";
  const hasKey = Boolean(config?.key_status[activeProvider]);
  const activeModel = config?.planner_models[activeProvider] ?? "";

  async function handleModeSelect(mode: Mode) {
    try {
      await ipc.setActiveMode(mode);
    } catch (err) {
      setDrawer({ kind: "error", text: formatError(err) });
    }
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    const trimmed = prompt.trim();
    if (!trimmed || isRunning) return;

    if (!hasKey) {
      setDrawer({
        kind: "error",
        text: `No ${activeProvider === "gemini" ? "Gemini" : "Groq"} API key saved yet.`,
        needsSettings: true,
      });
      return;
    }

    if (!activeModel) {
      setDrawer({
        kind: "error",
        text: "No model selected yet. Refresh models in Settings and pick one.",
        needsSettings: true,
      });
      return;
    }

    setDrawer({
      kind: "task",
      update: {
        status: "thinking",
        mode: activeMode,
        previous_step: null,
        active_step: "Reading active window...",
        summary: `Starting ${activeMode} task...`,
        metrics: null,
      },
    });

    try {
      await ipc.startTask(trimmed, activeMode);
      setPrompt("");
    } catch (err) {
      setDrawer({
        kind: "error",
        text: formatError(err),
        needsSettings: true,
      });
    }
  }

  async function handleAskSubmit(e: FormEvent) {
    e.preventDefault();
    if (!ask) return;
    const reply = askReply.trim();
    if (!reply) return;
    const token = ask.token;
    setAsk(null);
    setAskReply("");
    try {
      await ipc.submitAskReply(token, reply);
    } catch (err) {
      setDrawer({ kind: "error", text: formatError(err) });
    }
  }

  function handleAskCancel() {
    if (!ask) return;
    const token = ask.token;
    setAsk(null);
    setAskReply("");
    void ipc.submitAskReply(token, null);
  }

  return (
    <div className="flex h-full w-full items-start justify-center bg-transparent p-1">
      <div
        ref={containerRef}
        data-testid="command-bar-shell"
        className="flex max-h-full w-full flex-col overflow-hidden rounded-xl border bg-[var(--bg-canvas)] transition-colors"
        style={{
          borderColor:
            activeMode === "Drive"
              ? "rgba(255, 122, 69, 0.55)"
              : "var(--border-strong)",
        }}
      >
        <form
          onSubmit={(e) => void handleSubmit(e)}
          className="flex h-[54px] shrink-0 items-center gap-3 px-3.5"
        >
          {/* Left 12px status dot */}
          <span
            aria-hidden="true"
            className="h-3 w-3 shrink-0 rounded-full transition-colors"
            style={
              activeMode === "Drive" || isRunning
                ? { backgroundColor: "var(--accent-primary)" }
                : {
                    border: "1.5px solid var(--text-muted)",
                    backgroundColor: "transparent",
                  }
            }
          />

          {/* Center borderless input */}
          <input
            ref={inputRef}
            type="text"
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            placeholder="Tell 0VR1D3 what to do..."
            autoComplete="off"
            spellCheck={false}
            disabled={isRunning}
            className="min-w-0 flex-1 bg-transparent text-[14px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:outline-none disabled:opacity-60"
          />

          {/* Right 4-mode selector (verbatim exec_core::types::Mode values) */}
          <div
            role="radiogroup"
            aria-label="Execution mode"
            className="flex shrink-0 items-center rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-surface)] p-0.5"
          >
            {MODE_OPTIONS.map((opt) => {
              const selected = activeMode === opt.value;
              const isDrive = opt.value === "Drive";
              return (
                <button
                  key={opt.value}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  disabled={isRunning}
                  title={`Mode: ${opt.value}`}
                  onClick={() => void handleModeSelect(opt.value)}
                  className="rounded-md px-2 py-1 text-[11px] font-medium transition-colors focus-visible:outline-1 focus-visible:outline-[var(--accent-primary)] disabled:opacity-50"
                  style={
                    selected
                      ? isDrive
                        ? {
                            backgroundColor: "rgba(255, 122, 69, 0.15)",
                            color: "var(--accent-primary)",
                          }
                        : {
                            backgroundColor: "var(--bg-hover)",
                            color: "var(--text-primary)",
                          }
                      : {
                          color: "var(--text-secondary)",
                        }
                  }
                >
                  {opt.shortLabel}
                </button>
              );
            })}
          </div>

          {/* Stop hint badge */}
          <span
            title="Press Escape twice to stop an active task"
            className="font-mono-code shrink-0 rounded border border-[var(--border-hairline)] bg-[var(--bg-surface)] px-1.5 py-0.5 text-[11px] text-[var(--text-muted)]"
          >
            Esc ×2
          </span>
        </form>

        {/* Inline ask_user prompt card */}
        {ask && (
          <form
            onSubmit={(e) => void handleAskSubmit(e)}
            className="space-y-2.5 border-t border-[rgba(255,122,69,0.35)] bg-[var(--bg-surface)] px-3.5 py-3"
          >
            <div className="flex items-start justify-between gap-3">
              <p className="text-[13px] leading-snug text-[var(--text-primary)]">
                {ask.question}
              </p>
              <span className="font-mono-code shrink-0 rounded border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)]">
                {askRemaining}s
              </span>
            </div>
            <div className="flex items-center gap-2">
              <input
                ref={askInputRef}
                type="text"
                value={askReply}
                onChange={(e) => setAskReply(e.target.value)}
                placeholder="Type your reply..."
                autoComplete="off"
                className="min-w-0 flex-1 rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
              />
              <button
                type="button"
                onClick={handleAskCancel}
                className="shrink-0 rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2.5 py-1.5 text-[12px] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={!askReply.trim()}
                className="shrink-0 rounded-lg bg-[var(--accent-primary)] px-3 py-1.5 text-[12px] font-semibold text-zinc-950 disabled:opacity-40"
              >
                Reply
              </button>
            </div>
          </form>
        )}

        {/* Compact scrollable execution sub-drawer (docs/specs/interface.md §4) */}
        {drawer.kind === "task" && !ask && (
          <div
            data-testid="command-bar-drawer"
            className="matte-scroll max-h-48 min-h-0 overflow-y-auto border-t border-[var(--border-hairline)] bg-[var(--bg-surface)] px-3.5 py-2.5 text-[12px]"
          >
            {/* Line 1: previous step / outline */}
            <div className="flex min-h-5 items-start gap-2 text-[var(--text-secondary)]">
              <span
                aria-hidden="true"
                className="mt-0.5 w-3 shrink-0 text-center text-[11px] text-[var(--text-muted)]"
              >
                {drawer.update.previous_step ? "✓" : " "}
              </span>
              <span className="min-w-0 break-words">
                {drawer.update.previous_step ?? `${drawer.update.mode} outline pending`}
              </span>
            </div>

            {/* Line 2: active step + physical Stop/Resume buttons */}
            <div className="mt-0.5 flex min-h-6 items-start justify-between gap-2">
              <div className="flex min-w-0 items-start gap-2">
                <span
                  aria-hidden="true"
                  className="mt-1.5 h-2 w-2 shrink-0 rounded-full"
                  style={{
                    backgroundColor:
                      drawer.update.status === "failed"
                        ? "var(--danger-matte)"
                        : drawer.update.status === "stopped"
                          ? "var(--text-muted)"
                          : "var(--accent-primary)",
                  }}
                />
                <span className="min-w-0 break-words font-medium text-[var(--text-primary)]">
                  {drawer.update.active_step}
                </span>
              </div>
              {isActiveStatus(drawer.update.status) ? (
                <div className="flex shrink-0 items-center gap-1.5">
                  {(drawer.update.paused || drawer.update.status === "paused") && (
                    <button
                      type="button"
                      onClick={() => void ipc.resumeTask()}
                      className="shrink-0 rounded border border-[rgba(255,122,69,0.45)] bg-[rgba(255,122,69,0.15)] px-2.5 py-0.5 text-[11px] font-medium text-[var(--accent-primary)] hover:opacity-90 focus-visible:outline-1 focus-visible:outline-[var(--accent-primary)]"
                    >
                      Resume
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => void ipc.stopTask()}
                    className="shrink-0 rounded border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2.5 py-0.5 text-[11px] font-medium text-[var(--text-primary)] hover:bg-[var(--bg-hover)] focus-visible:outline-1 focus-visible:outline-[var(--accent-primary)]"
                  >
                    Stop
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  onClick={() => setDrawer({ kind: "idle" })}
                  className="shrink-0 text-[11px] text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
                >
                  Dismiss
                </button>
              )}
            </div>

            {/* Line 3: status / final summary + latency pill */}
            <div className="mt-1 flex min-h-5 items-start justify-between gap-2 text-[11px]">
              <span
                className="min-w-0 break-words"
                style={{
                  color:
                    drawer.update.status === "failed"
                      ? "#fda4af"
                      : "var(--text-secondary)",
                }}
              >
                {drawer.update.summary || `Running in ${drawer.update.mode} mode`}
              </span>
              <div className="flex shrink-0 items-center gap-2">
                {drawer.update.metrics && (
                  <span
                    title={
                      drawer.update.metrics.attempt_summary
                        ? `Step ${drawer.update.metrics.step} (${drawer.update.metrics.total_ms}ms) · ${drawer.update.metrics.attempt_summary}`
                        : `Step ${drawer.update.metrics.step} total ${drawer.update.metrics.total_ms}ms`
                    }
                    className="font-mono-code max-w-[260px] truncate rounded border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-1.5 py-0 text-[10px] text-[var(--text-muted)]"
                  >
                    {drawer.update.metrics.attempt_summary
                      ? `obs ${drawer.update.metrics.observe_ms}ms · ${drawer.update.metrics.attempt_summary}`
                      : `observe ${drawer.update.metrics.observe_ms}ms · llm ${drawer.update.metrics.llm_ms}ms`}
                  </span>
                )}
                <span className="font-mono-code text-[var(--text-muted)]">
                  {drawer.update.mode}
                </span>
              </div>
            </div>
          </div>
        )}

        {/* Inline error drawer */}
        {drawer.kind === "error" && (
          <div className="matte-scroll max-h-48 overflow-y-auto border-t border-[var(--border-hairline)] bg-[var(--bg-surface)] px-3.5 py-2.5">
            <div className="flex items-start justify-between gap-3">
              <p className="min-w-0 break-words text-[12px] text-[#fda4af]">
                {drawer.text}
              </p>
              <div className="flex shrink-0 items-center gap-2">
                {drawer.needsSettings && (
                  <button
                    type="button"
                    onClick={() => void ipc.openSettings()}
                    className="rounded border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2 py-0.5 text-[11px] text-[var(--accent-primary)] hover:bg-[var(--bg-hover)]"
                  >
                    Open Settings
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => setDrawer({ kind: "idle" })}
                  className="text-[11px] text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
                >
                  Dismiss
                </button>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

import { type FormEvent, useEffect, useRef, useState } from "react";
import {
  type AppConfigSnapshot,
  MODE_OPTIONS,
  type Mode,
  formatError,
  ipc,
} from "../lib/ipc";

interface ChatDrawerState {
  status: "idle" | "sending" | "reply" | "error";
  model?: string;
  provider?: string;
  elapsedMs?: number;
  text: string;
  needsSettings?: boolean;
}

export function CommandBarWindow() {
  const [config, setConfig] = useState<AppConfigSnapshot | null>(null);
  const [prompt, setPrompt] = useState("");
  const [drawer, setDrawer] = useState<ChatDrawerState>({
    status: "idle",
    text: "",
  });
  const inputRef = useRef<HTMLInputElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
    let mounted = true;
    void ipc.getAppState().then((snap) => {
      if (mounted) setConfig(snap);
    });
    const unlistenPromise = ipc.onStateChange((snap) => {
      if (mounted) setConfig(snap);
    });
    return () => {
      mounted = false;
      void unlistenPromise.then((u) => u());
    };
  }, []);

  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") {
        e.preventDefault();
        void ipc.closeCommandBar();
      }
    }
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const height = Math.ceil(el.getBoundingClientRect().height) + 8;
    void ipc.resizeCommandBar(height);
  }, [drawer]);

  const activeMode: Mode = config?.mode ?? "DryRun";
  const activeProvider = config?.active_provider ?? "gemini";
  const hasKey = Boolean(config?.key_status[activeProvider]);
  const activeModel = config?.planner_models[activeProvider] ?? "";

  async function handleModeSelect(mode: Mode) {
    try {
      await ipc.setActiveMode(mode);
    } catch (err) {
      setDrawer({
        status: "error",
        text: formatError(err),
      });
    }
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    const trimmed = prompt.trim();
    if (!trimmed || drawer.status === "sending") return;

    if (!hasKey) {
      setDrawer({
        status: "error",
        text: `No ${activeProvider === "gemini" ? "Gemini" : "Groq"} API key saved yet.`,
        needsSettings: true,
      });
      return;
    }
    if (!activeModel) {
      setDrawer({
        status: "error",
        text: "No model selected yet. Refresh models in Settings and pick one.",
        needsSettings: true,
      });
      return;
    }

    const started = performance.now();
    setDrawer({
      status: "sending",
      provider: activeProvider,
      model: activeModel,
      text: "Waiting for response...",
    });
    try {
      const reply = await ipc.sendTypedChat(activeProvider, activeModel, trimmed);
      setDrawer({
        status: "reply",
        provider: activeProvider,
        model: activeModel,
        elapsedMs: Math.round(performance.now() - started),
        text: reply,
      });
      setPrompt("");
    } catch (err) {
      setDrawer({
        status: "error",
        provider: activeProvider,
        model: activeModel,
        text: formatError(err),
        needsSettings: true,
      });
    }
  }

  return (
    <div className="flex h-full w-full items-start justify-center bg-transparent p-1">
      <div
        ref={containerRef}
        className="w-full overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--bg-canvas)]"
      >
        <form
          onSubmit={(e) => void handleSubmit(e)}
          className="flex h-[54px] items-center gap-3 px-3.5"
        >
          {/* Left 12px status dot */}
          <span
            aria-hidden="true"
            className="h-3 w-3 shrink-0 rounded-full transition-colors"
            style={
              activeMode === "Drive"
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
            className="min-w-0 flex-1 bg-transparent text-[14px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:outline-none"
          />

          {/* Right 4-mode selector */}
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
                  title={`Mode: ${opt.value}`}
                  onClick={() => void handleModeSelect(opt.value)}
                  className="rounded-md px-2 py-1 text-[11px] font-medium transition-colors focus-visible:outline-1 focus-visible:outline-[var(--accent-primary)]"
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

        {/* Compact response / status drawer */}
        {drawer.status !== "idle" && (
          <div className="border-t border-[var(--border-hairline)] bg-[var(--bg-surface)] px-3.5 py-3">
            <div className="mb-1.5 flex items-center justify-between gap-2 text-[11px]">
              <div className="flex min-w-0 items-center gap-2">
                <span
                  aria-hidden="true"
                  className="h-1.5 w-1.5 shrink-0 rounded-full"
                  style={{
                    backgroundColor:
                      drawer.status === "error"
                        ? "var(--danger-matte)"
                        : drawer.status === "sending"
                          ? "var(--accent-primary)"
                          : "rgba(255, 122, 69, 0.75)",
                  }}
                />
                <span className="font-mono-code truncate text-[var(--text-secondary)]">
                  {drawer.model
                    ? `${drawer.provider}/${drawer.model}`
                    : activeProvider}
                </span>
                {drawer.elapsedMs !== undefined && (
                  <span className="font-mono-code shrink-0 text-[var(--text-muted)]">
                    {(drawer.elapsedMs / 1000).toFixed(2)}s
                  </span>
                )}
              </div>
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
                  onClick={() => setDrawer({ status: "idle", text: "" })}
                  className="text-[11px] text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
                >
                  Dismiss
                </button>
              </div>
            </div>
            <p
              className="max-h-44 overflow-y-auto text-[13px] leading-relaxed whitespace-pre-wrap"
              style={{
                color:
                  drawer.status === "error"
                    ? "#fda4af"
                    : "var(--text-primary)",
              }}
            >
              {drawer.text}
            </p>
          </div>
        )}
      </div>
    </div>
  );
}

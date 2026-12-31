import { type FormEvent, useEffect, useState } from "react";
import {
  type AppConfigSnapshot,
  type HistoryEntry,
  type ModelInfo,
  type ModelSuggestion,
  PROVIDER_OPTIONS,
  type Provider,
  formatError,
  ipc,
} from "../lib/ipc";

interface Feedback {
  tone: "ok" | "error" | "info";
  message: string;
}

export function SettingsWindow() {
  const [config, setConfig] = useState<AppConfigSnapshot | null>(null);
  const [provider, setProvider] = useState<Provider>("gemini");
  const [apiKeyInput, setApiKeyInput] = useState("");
  const [modelsByProvider, setModelsByProvider] = useState<
    Partial<Record<Provider, ModelInfo[]>>
  >({});
  const [history, setHistory] = useState<HistoryEntry[]>([]);
  const [suggestion, setSuggestion] = useState<ModelSuggestion | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<Feedback | null>(null);

  useEffect(() => {
    document.body.classList.add("settings-surface");
    document.documentElement.dataset.window = "settings";
    document.body.dataset.window = "settings";
    let mounted = true;
    void ipc.getAppState().then((snap) => {
      if (!mounted) return;
      setConfig(snap);
      setProvider(snap.active_provider);
    });
    void ipc.getTaskHistory().then((entries) => {
      if (mounted) setHistory(entries);
    });
    const unlistenPromise = ipc.onStateChange((snap) => {
      if (mounted) setConfig(snap);
    });
    return () => {
      mounted = false;
      document.body.classList.remove("settings-surface");
      void unlistenPromise.then((u) => u());
    };
  }, []);

  async function handleClearHistory() {
    try {
      await ipc.clearTaskHistory();
      setHistory([]);
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    }
  }

  const hasKey = Boolean(config?.key_status[provider]);
  const liveModels = modelsByProvider[provider] ?? [];
  const visionModels = liveModels.filter((m) => m.supports_vision);
  const selectedPlanner = config?.planner_models[provider] ?? "";
  const selectedVision = config?.vision_models[provider] ?? "";
  const providerLabel =
    PROVIDER_OPTIONS.find((opt) => opt.value === provider)?.label ?? provider;

  async function selectProvider(next: Provider) {
    setProvider(next);
    setApiKeyInput("");
    setFeedback(null);
    try {
      await ipc.setActiveProvider(next);
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    }
  }

  async function handleSaveKey(e: FormEvent) {
    e.preventDefault();
    const raw = apiKeyInput.trim();
    if (!raw) {
      setFeedback({ tone: "error", message: "Enter an API key before saving." });
      return;
    }
    setBusy("save");
    setFeedback(null);
    try {
      await ipc.saveApiKey(provider, raw);
      // Clear key from React state immediately after submission to Rust.
      setApiKeyInput("");
      setFeedback({
        tone: "ok",
        message: `${providerLabel} key saved. Click Test Key or Refresh Models to verify.`,
      });
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    } finally {
      setBusy(null);
    }
  }

  async function handleDeleteKey() {
    setBusy("delete");
    setFeedback(null);
    try {
      await ipc.deleteApiKey(provider);
      setModelsByProvider((prev) => ({ ...prev, [provider]: [] }));
      setFeedback({ tone: "info", message: `${providerLabel} key removed.` });
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    } finally {
      setBusy(null);
    }
  }

  async function handleTestKey() {
    setBusy("test");
    setFeedback(null);
    try {
      const count = await ipc.testProviderKey(provider);
      setFeedback({
        tone: "ok",
        message: `${providerLabel} key verified (${count} usable models available).`,
      });
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    } finally {
      setBusy(null);
    }
  }

  async function handleRefreshModels() {
    setBusy("refresh");
    setFeedback(null);
    try {
      const models = await ipc.listProviderModels(provider);
      setModelsByProvider((prev) => ({ ...prev, [provider]: models }));
      if (models.length === 0) {
        setFeedback({
          tone: "error",
          message: `${providerLabel} returned no usable chat/vision models.`,
        });
        return;
      }
      const nextPlanner = models.some((m) => m.id === selectedPlanner)
        ? selectedPlanner
        : models[0].id;
      const visionPool = models.filter((m) => m.supports_vision);
      const nextVision = visionPool.some((m) => m.id === selectedVision)
        ? selectedVision
        : (visionPool[0]?.id ?? null);
      await ipc.setActiveModels(provider, nextPlanner, nextVision);
      setFeedback({
        tone: "ok",
        message: `Loaded ${models.length} live ${providerLabel} models.`,
      });
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    } finally {
      setBusy(null);
    }
  }

  async function handleModelChange(
    kind: "planner" | "vision",
    value: string,
  ) {
    const nextPlanner = kind === "planner" ? value || null : selectedPlanner || null;
    const nextVision = kind === "vision" ? value || null : selectedVision || null;
    try {
      await ipc.setActiveModels(provider, nextPlanner, nextVision);
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    }
  }

  const anyKeySaved = Boolean(
    config && Object.values(config.key_status).some(Boolean),
  );

  async function handleSuggestModels() {
    setBusy("suggest");
    setFeedback(null);
    try {
      const rec = await ipc.suggestBestModels();
      setSuggestion(rec);
      setModelsByProvider((prev) => ({ ...prev, ...rec.healthy_catalog }));
      setFeedback({
        tone: rec.primary ? "ok" : "error",
        message: rec.reason,
      });
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    } finally {
      setBusy(null);
    }
  }

  async function handleApplySuggestion() {
    if (!suggestion) return;
    setBusy("apply");
    setFeedback(null);
    try {
      await ipc.applyModelSuggestion(suggestion);
      if (suggestion.primary) {
        setProvider(suggestion.primary.provider);
      }
      setFeedback({
        tone: "ok",
        message: "Applied recommended primary, backup chain, and vision model.",
      });
    } catch (err) {
      setFeedback({ tone: "error", message: formatError(err) });
    } finally {
      setBusy(null);
    }
  }

  return (
    <div
      data-testid="settings-scroll-container"
      className="matte-scroll h-screen w-screen overflow-y-auto overflow-x-hidden bg-[#0F0F11]"
    >
      <main className="mx-auto min-h-0 max-w-2xl space-y-6 p-6 pb-10 text-[var(--text-primary)]">
      <header className="flex items-end justify-between border-b border-[var(--border-hairline)] pb-4">
        <div>
          <h1 className="text-[16px] font-semibold tracking-tight">Settings</h1>
          <p className="mt-1 text-[12px] text-[var(--text-secondary)]">
            Configure your live model provider and verify typed responses.
          </p>
        </div>
        <button
          type="button"
          onClick={() => {
            void ipc.openCommandBar().catch((err) => {
              setFeedback({ tone: "error", message: formatError(err) });
            });
          }}
          className="rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-surface)] px-3 py-1.5 text-[12px] text-[var(--text-primary)] hover:bg-[var(--bg-hover)]"
        >
          Open Command Bar
        </button>
      </header>

      {/* Section 1: Providers & API Keys */}
      <section className="space-y-4 rounded-xl border border-[var(--border-hairline)] bg-[var(--bg-surface)] p-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-[14px] font-medium">Providers & API Keys</h2>
            <p className="mt-0.5 text-[12px] text-[var(--text-secondary)]">
              Storage: {config?.secret_backend ?? "Checking..."}
            </p>
          </div>
          <div
            role="radiogroup"
            aria-label="Provider"
            className="flex items-center rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] p-0.5"
          >
            {PROVIDER_OPTIONS.map((opt) => {
              const selected = provider === opt.value;
              return (
                <button
                  key={opt.value}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  onClick={() => void selectProvider(opt.value)}
                  className="rounded-md px-3 py-1 text-[12px] font-medium transition-colors"
                  style={
                    selected
                      ? {
                          backgroundColor: "rgba(255, 122, 69, 0.15)",
                          color: "var(--accent-primary)",
                        }
                      : { color: "var(--text-secondary)" }
                  }
                >
                  {opt.label}
                </button>
              );
            })}
          </div>
        </div>

        <form onSubmit={(e) => void handleSaveKey(e)} className="space-y-2">
          <div className="flex items-center justify-between">
            <label
              htmlFor="provider-api-key"
              className="text-[12px] text-[var(--text-secondary)]"
            >
              {providerLabel} API key
            </label>
            <span
              className="font-mono-code text-[11px]"
              style={{
                color: hasKey
                  ? "var(--accent-primary)"
                  : "var(--text-muted)",
              }}
            >
              {hasKey ? "key saved" : "not configured"}
            </span>
          </div>
          <div className="flex gap-2">
            <input
              id="provider-api-key"
              type="password"
              value={apiKeyInput}
              onChange={(e) => setApiKeyInput(e.target.value)}
              placeholder={
                hasKey ? "Enter new key to replace saved key" : `Paste ${providerLabel} key`
              }
              autoComplete="off"
              spellCheck={false}
              className="font-mono-code min-w-0 flex-1 rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-2 text-[12px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
            />
            <button
              type="submit"
              disabled={busy !== null}
              className="shrink-0 rounded-lg bg-[var(--accent-primary)] px-3.5 py-2 text-[12px] font-semibold text-zinc-950 disabled:opacity-50"
            >
              {busy === "save" ? "Saving..." : "Save Key"}
            </button>
          </div>
        </form>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={!hasKey || busy !== null}
            onClick={() => void handleTestKey()}
            className="rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-1.5 text-[12px] text-[var(--text-primary)] hover:bg-[var(--bg-hover)] disabled:opacity-40"
          >
            {busy === "test" ? "Testing..." : "Test Key"}
          </button>
          <button
            type="button"
            disabled={!hasKey || busy !== null}
            onClick={() => void handleRefreshModels()}
            className="rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-1.5 text-[12px] text-[var(--text-primary)] hover:bg-[var(--bg-hover)] disabled:opacity-40"
          >
            {busy === "refresh" ? "Refreshing..." : "Refresh Models"}
          </button>
          {hasKey && (
            <button
              type="button"
              disabled={busy !== null}
              onClick={() => void handleDeleteKey()}
              className="ml-auto rounded-lg border border-[var(--border-hairline)] px-3 py-1.5 text-[12px] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[#fda4af] disabled:opacity-40"
            >
              Delete Key
            </button>
          )}
        </div>

        {feedback && (
          <p
            role="status"
            className="rounded-lg border px-3 py-2 text-[12px]"
            style={
              feedback.tone === "error"
                ? {
                    borderColor: "rgba(225, 29, 72, 0.4)",
                    backgroundColor: "rgba(225, 29, 72, 0.08)",
                    color: "#fda4af",
                  }
                : feedback.tone === "ok"
                  ? {
                      borderColor: "rgba(255, 122, 69, 0.35)",
                      backgroundColor: "rgba(255, 122, 69, 0.08)",
                      color: "var(--text-primary)",
                    }
                  : {
                      borderColor: "var(--border-hairline)",
                      backgroundColor: "var(--bg-canvas)",
                      color: "var(--text-secondary)",
                    }
            }
          >
            {feedback.message}
          </p>
        )}

        {/* Live Model Pickers */}
        <div className="grid grid-cols-1 gap-3 border-t border-[var(--border-hairline)] pt-4 sm:grid-cols-2">
          <div className="space-y-1.5">
            <label
              htmlFor="planner-model"
              className="text-[12px] text-[var(--text-secondary)]"
            >
              Planner model
            </label>
            <select
              id="planner-model"
              value={selectedPlanner}
              onChange={(e) => void handleModelChange("planner", e.target.value)}
              disabled={liveModels.length === 0}
              className="font-mono-code w-full rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2.5 py-2 text-[11px] text-[var(--text-primary)] disabled:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
            >
              {liveModels.length === 0 ? (
                <option value={selectedPlanner}>
                  {selectedPlanner || "Refresh models to load list"}
                </option>
              ) : (
                liveModels.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.id}
                  </option>
                ))
              )}
            </select>
          </div>

          <div className="space-y-1.5">
            <label
              htmlFor="vision-model"
              className="text-[12px] text-[var(--text-secondary)]"
            >
              Vision model
            </label>
            <select
              id="vision-model"
              value={selectedVision}
              onChange={(e) => void handleModelChange("vision", e.target.value)}
              disabled={visionModels.length === 0}
              className="font-mono-code w-full rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2.5 py-2 text-[11px] text-[var(--text-primary)] disabled:text-[var(--text-muted)] focus:border-[var(--accent-primary)] focus:outline-none"
            >
              {visionModels.length === 0 ? (
                <option value={selectedVision}>
                  {selectedVision || "No vision models loaded"}
                </option>
              ) : (
                visionModels.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.id}
                  </option>
                ))
              )}
            </select>
          </div>
        </div>

        <div className="space-y-3 border-t border-[var(--border-hairline)] pt-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <label className="flex cursor-pointer items-center gap-2.5 text-[12px] text-[var(--text-primary)]">
              <input
                type="checkbox"
                checked={config?.smart_auto ?? true}
                onChange={(e) => {
                  const next = e.target.checked;
                  void ipc.setSmartAuto(next).catch((err) => {
                    setFeedback({ tone: "error", message: formatError(err) });
                  });
                }}
                className="h-3.5 w-3.5 accent-[var(--accent-primary)]"
              />
              <span>Smart Auto (recommended)</span>
            </label>
            <button
              type="button"
              disabled={!anyKeySaved || busy !== null}
              onClick={() => void handleSuggestModels()}
              className="rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-1.5 text-[12px] font-medium text-[var(--text-primary)] hover:bg-[var(--bg-hover)] disabled:opacity-40"
              style={
                anyKeySaved && busy === null
                  ? { borderColor: "rgba(255, 122, 69, 0.45)" }
                  : undefined
              }
            >
              {busy === "suggest" ? "Checking live models..." : "Suggest Best Models"}
            </button>
          </div>

          {suggestion && (
            <div className="space-y-2.5 rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] p-3">
              <p className="text-[12px] text-[var(--text-secondary)]">
                {suggestion.reason}
              </p>
              <dl className="space-y-1.5 text-[12px]">
                <div className="flex items-center justify-between gap-3">
                  <dt className="shrink-0 text-[var(--text-secondary)]">Primary planner</dt>
                  <dd className="flex min-w-0 items-center gap-2">
                    <span className="font-mono-code truncate text-[11px] text-[var(--text-primary)]">
                      {suggestion.primary
                        ? `${suggestion.primary.provider}/${suggestion.primary.model}`
                        : "none"}
                    </span>
                    {suggestion.primary && (
                      <span
                        className="font-mono-code shrink-0 rounded px-1.5 py-0.5 text-[10px]"
                        style={{
                          backgroundColor: "rgba(255, 122, 69, 0.14)",
                          color: "var(--accent-primary)",
                        }}
                      >
                        {suggestion.primary.latency_ms !== null
                          ? `${suggestion.primary.latency_ms}ms`
                          : suggestion.primary.headroom_badge}
                      </span>
                    )}
                  </dd>
                </div>

                <div className="flex items-center justify-between gap-3">
                  <dt className="shrink-0 text-[var(--text-secondary)]">Backup chain</dt>
                  <dd className="font-mono-code truncate text-[11px] text-[var(--text-secondary)]">
                    {suggestion.backup_chain.length > 0
                      ? suggestion.backup_chain
                          .slice(0, 3)
                          .map((b) => `${b.provider}/${b.model}`)
                          .join(", ")
                      : "none"}
                  </dd>
                </div>

                <div className="flex items-center justify-between gap-3">
                  <dt className="shrink-0 text-[var(--text-secondary)]">Vision model</dt>
                  <dd className="flex min-w-0 items-center gap-2">
                    <span className="font-mono-code truncate text-[11px] text-[var(--text-primary)]">
                      {suggestion.vision_model
                        ? `${suggestion.vision_model.provider}/${suggestion.vision_model.model}`
                        : "text-only"}
                    </span>
                    {suggestion.vision_model && (
                      <span className="font-mono-code shrink-0 rounded border border-[var(--border-hairline)] px-1.5 py-0.5 text-[10px] text-[var(--text-secondary)]">
                        {suggestion.vision_model.headroom_badge}
                      </span>
                    )}
                  </dd>
                </div>
              </dl>

              {suggestion.primary && (
                <div className="flex justify-end pt-1">
                  <button
                    type="button"
                    disabled={busy !== null}
                    onClick={() => void handleApplySuggestion()}
                    className="rounded-lg bg-[var(--accent-primary)] px-3 py-1.5 text-[12px] font-semibold text-zinc-950 disabled:opacity-50"
                  >
                    {busy === "apply" ? "Applying..." : "Apply Recommendation"}
                  </button>
                </div>
              )}
            </div>
          )}

          <label className="flex cursor-pointer items-center gap-2.5 text-[12px] text-[var(--text-secondary)]">
            <input
              type="checkbox"
              checked={config?.prefer_fastest_text ?? true}
              onChange={(e) => {
                const next = e.target.checked;
                void ipc.setPreferFastestText(next).catch((err) => {
                  setFeedback({ tone: "error", message: formatError(err) });
                });
              }}
              className="h-3.5 w-3.5 accent-[var(--accent-primary)]"
            />
            <span>
              Prefer fastest text provider (Groq for text turns, Gemini for vision turns)
            </span>
          </label>
        </div>

        <p className="border-t border-[var(--border-hairline)] pt-3 text-[12px] text-[var(--text-secondary)]">
          Screen content outside blocked apps is sent to your chosen provider.
          Any other saved provider with a selected model joins the automatic failover pool (Gemini, Groq, and NVIDIA NIM).
          <span className="ml-1 text-[var(--text-muted)]">
            OpenRouter arrives in Step 10.
          </span>
        </p>
      </section>

      {/* Section 2: Voice & Hotkeys */}
      <section
        aria-labelledby="settings-voice-heading"
        className="space-y-3 rounded-xl border border-[var(--border-hairline)] bg-[var(--bg-surface)] p-5"
      >
        <div className="flex items-center justify-between gap-2">
          <div>
            <h2 id="settings-voice-heading" className="text-[14px] font-medium">
              Voice & Hotkeys
            </h2>
            <p className="mt-0.5 text-[12px] text-[var(--text-secondary)]">
              Push-to-talk (Groq Whisper + Gemini fallback) and Windows TTS arrive in Step 8.
            </p>
          </div>
          <span className="font-mono-code shrink-0 rounded border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2 py-0.5 text-[10px] text-[var(--text-muted)]">
            Step 8
          </span>
        </div>
        <dl className="grid grid-cols-1 gap-2 border-t border-[var(--border-hairline)] pt-3 text-[12px] sm:grid-cols-2">
          <div className="flex items-center justify-between rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-2">
            <dt className="text-[var(--text-secondary)]">Hold-to-talk</dt>
            <dd className="font-mono-code text-[11px] text-[var(--text-primary)]">
              Ctrl+Alt+Space
            </dd>
          </div>
          <div className="flex items-center justify-between rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-2">
            <dt className="text-[var(--text-secondary)]">Emergency Stop</dt>
            <dd className="font-mono-code text-[11px] text-[var(--accent-primary)]">
              Esc ×2
            </dd>
          </div>
        </dl>
      </section>

      {/* Section 3: Safety & Blocked Apps */}
      <section
        aria-labelledby="settings-safety-heading"
        className="space-y-3 rounded-xl border border-[var(--border-hairline)] bg-[var(--bg-surface)] p-5"
      >
        <h2 id="settings-safety-heading" className="text-[14px] font-medium">
          Safety & Blocked Apps
        </h2>
        <ul className="space-y-1.5 text-[12px] text-[var(--text-secondary)]">
          <li>API keys never leave Rust or get written to JSON, .env, or browser storage.</li>
          <li>Esc twice cancels immediately; Send, Delete, Pay, and Install always require physical click approval.</li>
          <li>Password fields, shells, password managers, elevated windows, and 0VR1D3 (ovr1d3.exe) are hard-blocked.</li>
        </ul>
        <p className="border-t border-[var(--border-hairline)] pt-3 text-[11px] text-[var(--text-muted)]">
          Default blocked processes include cmd.exe, powershell.exe, pwsh.exe, windowsterminal.exe, keepassxc.exe, 1password.exe, bitwarden.exe, and ovr1d3.exe.
        </p>
      </section>

      {/* Section 4: Recipes & History (read-only JSONL written by Rust) */}
      <section
        aria-labelledby="settings-recipes-heading"
        className="space-y-3 rounded-xl border border-[var(--border-hairline)] bg-[var(--bg-surface)] p-5"
      >
        <div className="flex items-center justify-between gap-2">
          <div>
            <h2 id="settings-recipes-heading" className="text-[14px] font-medium">
              Recipes & History
            </h2>
            <p className="mt-0.5 text-[12px] text-[var(--text-secondary)]">
              Local task history with secrets and blocked window titles redacted. Saved zero-AI recipes arrive in Step 10.
            </p>
          </div>
          {history.length > 0 && (
            <button
              type="button"
              onClick={() => void handleClearHistory()}
              className="shrink-0 rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2.5 py-1 text-[12px] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            >
              Clear
            </button>
          )}
        </div>

        <div className="rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-2.5 text-[12px] text-[var(--text-muted)]">
          No saved recipes yet.
        </div>

        {history.length === 0 ? (
          <p className="rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-3 py-3 text-[12px] text-[var(--text-muted)]">
            No completed runs yet.
          </p>
        ) : (
          <ul className="divide-y divide-[var(--border-hairline)] overflow-hidden rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)]">
            {history.map((entry, idx) => (
              <li key={`${entry.timestamp_ms}-${idx}`} className="space-y-1 px-3 py-2.5">
                <div className="flex items-center justify-between gap-2">
                  <span className="min-w-0 truncate text-[12px] font-medium text-[var(--text-primary)]">
                    {entry.goal}
                  </span>
                  <div className="flex shrink-0 items-center gap-1.5">
                    <span className="font-mono-code rounded border border-[var(--border-hairline)] px-1.5 py-0 text-[10px] text-[var(--text-secondary)]">
                      {entry.mode}
                    </span>
                    <span
                      className="font-mono-code rounded px-1.5 py-0 text-[10px]"
                      style={
                        entry.status === "done"
                          ? {
                              backgroundColor: "rgba(255, 122, 69, 0.14)",
                              color: "var(--accent-primary)",
                            }
                          : entry.status === "failed"
                            ? {
                                backgroundColor: "rgba(225, 29, 72, 0.14)",
                                color: "#fda4af",
                              }
                            : {
                                backgroundColor: "var(--bg-surface)",
                                color: "var(--text-secondary)",
                              }
                      }
                    >
                      {entry.status}
                    </span>
                  </div>
                </div>
                <p className="break-words text-[11px] text-[var(--text-secondary)]">
                  {entry.summary}
                </p>
                <div className="font-mono-code flex flex-wrap items-center gap-2 text-[10px] text-[var(--text-muted)]">
                  <span>{entry.steps} steps</span>
                  <span>{entry.total_ms}ms</span>
                  {entry.provider_model && (
                    <span className="truncate">{entry.provider_model}</span>
                  )}
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>
      </main>
    </div>
  );
}

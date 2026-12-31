import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

/** Exact mirror of `exec_core::types::Mode`. */
export type Mode = "DryRun" | "Guide" | "Background" | "Drive";

/** Exact mirror of `planner::Provider`. */
export type Provider = "gemini" | "groq" | "nvidia_nim";

/** Exact mirror of `planner::ModelInfo`. */
export interface ModelInfo {
  id: string;
  display_name: string;
  supports_vision: boolean;
  context_window: number | null;
}

/** Non-secret session state synchronized from Rust. */
export interface AppConfigSnapshot {
  mode: Mode;
  active_provider: Provider;
  planner_models: Partial<Record<Provider, string>>;
  vision_models: Partial<Record<Provider, string>>;
  prefer_fastest_text?: boolean;
  smart_auto?: boolean;
  key_status: Partial<Record<Provider, boolean>>;
  secret_backend: string;
}

/** One recommended model slot returned by `suggest_best_models`. */
export interface RecommendedModel {
  provider: Provider;
  model: string;
  supports_vision: boolean;
  latency_ms: number | null;
  headroom_badge: string;
}

/** Per-provider health summary from `suggest_best_models`. */
export interface ProviderSuggestionSummary {
  provider: Provider;
  live_models: number;
  healthy_models: number;
  skipped_models: number;
  error: string | null;
}

/** Structured recommendation returned by `suggest_best_models`. */
export interface ModelSuggestion {
  primary: RecommendedModel | null;
  backup_chain: RecommendedModel[];
  vision_model: RecommendedModel | null;
  reason: string;
  providers: ProviderSuggestionSummary[];
  healthy_catalog: Partial<Record<Provider, ModelInfo[]>>;
}

/** Per-step latency telemetry emitted after planning each turn. */
export interface StepMetrics {
  step: number;
  observe_ms: number;
  llm_ms: number;
  total_ms: number;
  attempt_summary?: string | null;
}

/** Live lifecycle states emitted to `OrbWindow` and `CommandBarWindow`. */
export type TaskStatus =
  | "idle"
  | "thinking"
  | "waiting_approval"
  | "paused"
  | "done"
  | "stopped"
  | "failed";

/** Live status event emitted during task execution. */
export interface TaskUpdate {
  status: TaskStatus;
  mode: Mode;
  previous_step: string | null;
  active_step: string;
  summary: string;
  metrics: StepMetrics | null;
  paused?: boolean;
}

/** Inline question payload emitted when the planner calls `ask_user`. */
export interface AskPayload {
  token: number;
  question: string;
  timeout_secs: number;
}

/** Read-only task history entry loaded from `%LOCALAPPDATA%\0VR1D3\history.jsonl`. */
export interface HistoryEntry {
  timestamp_ms: number;
  goal: string;
  mode: Mode;
  status: "done" | "stopped" | "failed";
  summary: string;
  steps: number;
  total_ms: number;
  provider_model?: string | null;
}

/** Details rendered inside the lazy `ApprovalCardWindow`. */
export interface ApprovalPayload {
  token: number;
  action: string;
  target: string;
  reason: string;
  timeout_secs: number;
}

/** Logical bounding rect of the Approve button inside `ApprovalCardWindow`. */
export interface ButtonRectDto {
  x: number;
  y: number;
  w: number;
  h: number;
  device_pixel_ratio: number;
}

export const MODE_OPTIONS: ReadonlyArray<{
  value: Mode;
  shortLabel: string;
  eyebrow: string;
}> = [
  { value: "DryRun", shortLabel: "Dry", eyebrow: "DRY RUN" },
  { value: "Guide", shortLabel: "Guide", eyebrow: "GUIDE" },
  { value: "Background", shortLabel: "Bg", eyebrow: "BG" },
  { value: "Drive", shortLabel: "Drive", eyebrow: "DRIVE" },
];

export const PROVIDER_OPTIONS: ReadonlyArray<{
  value: Provider;
  label: string;
}> = [
  { value: "gemini", label: "Gemini" },
  { value: "groq", label: "Groq" },
  { value: "nvidia_nim", label: "NVIDIA NIM" },
];

export function formatError(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

export const ipc = {
  getAppState: () => invoke<AppConfigSnapshot>("get_app_state"),
  setActiveMode: (mode: Mode) => invoke<void>("set_active_mode", { mode }),
  setActiveProvider: (provider: Provider) =>
    invoke<void>("set_active_provider", { provider }),
  setActiveModels: (
    provider: Provider,
    plannerModel: string | null,
    visionModel: string | null,
  ) =>
    invoke<void>("set_active_models", {
      provider,
      plannerModel,
      visionModel,
    }),
  setPreferFastestText: (prefer: boolean) =>
    invoke<void>("set_prefer_fastest_text", { prefer }),
  setSmartAuto: (enabled: boolean) =>
    invoke<void>("set_smart_auto", { enabled }),
  suggestBestModels: () => invoke<ModelSuggestion>("suggest_best_models"),
  applyModelSuggestion: (suggestion: ModelSuggestion) =>
    invoke<void>("apply_model_suggestion", { suggestion }),

  saveApiKey: (provider: Provider, key: string) =>
    invoke<void>("save_api_key", { provider, key }),
  hasApiKey: (provider: Provider) =>
    invoke<boolean>("has_api_key", { provider }),
  deleteApiKey: (provider: Provider) =>
    invoke<void>("delete_api_key", { provider }),
  testProviderKey: (provider: Provider) =>
    invoke<number>("test_provider_key", { provider }),
  listProviderModels: (provider: Provider) =>
    invoke<ModelInfo[]>("list_provider_models", { provider }),
  sendTypedChat: (provider: Provider, model: string, prompt: string) =>
    invoke<string>("send_typed_chat", { provider, model, prompt }),
  startTask: (goal: string, mode: Mode) =>
    invoke<void>("start_task", { goal, mode }),
  stopTask: () => invoke<void>("stop_task"),
  resumeTask: () => invoke<void>("resume_task"),

  getPendingAsk: () => invoke<AskPayload | null>("get_pending_ask"),
  submitAskReply: (token: number, reply: string | null) =>
    invoke<void>("submit_ask_reply", { token, reply }),

  getTaskHistory: () => invoke<HistoryEntry[]>("get_task_history"),
  clearTaskHistory: () => invoke<void>("clear_task_history"),

  getPendingApproval: () =>
    invoke<ApprovalPayload | null>("get_pending_approval"),
  submitApproval: (
    token: number,
    approved: boolean,
    buttonRect: ButtonRectDto | null,
  ) => invoke<string>("submit_approval", { token, approved, buttonRect }),

  openCommandBar: () => invoke<void>("open_command_bar"),
  toggleCommandBar: () => invoke<void>("toggle_command_bar"),
  closeCommandBar: () => invoke<void>("close_command_bar"),
  resizeCommandBar: (height: number) =>
    invoke<void>("resize_command_bar", { height }),
  openSettings: () => invoke<void>("open_settings"),
  closeSettings: () => invoke<void>("close_settings"),

  onStateChange: (cb: (snap: AppConfigSnapshot) => void): Promise<UnlistenFn> =>
    listen<AppConfigSnapshot>("ovr1d3://state", (event) => cb(event.payload)),
  onTaskUpdate: (cb: (update: TaskUpdate) => void): Promise<UnlistenFn> =>
    listen<TaskUpdate>("ovr1d3://task", (event) => cb(event.payload)),
  onAskRequest: (cb: (payload: AskPayload | null) => void): Promise<UnlistenFn> =>
    listen<AskPayload | null>("ovr1d3://ask", (event) => cb(event.payload)),
  onApprovalWarning: (cb: (msg: string) => void): Promise<UnlistenFn> =>
    listen<string>("ovr1d3://approval-warning", (event) => cb(event.payload)),
};

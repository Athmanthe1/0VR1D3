import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApprovalCardWindow } from "../components/ApprovalCardWindow";
import { CommandBarWindow } from "../components/CommandBarWindow";
import { SettingsWindow } from "../components/SettingsWindow";
import type {
  AppConfigSnapshot,
  ApprovalPayload,
  HistoryEntry,
  TaskUpdate,
} from "../lib/ipc";

type EventCb<T> = (payload: T) => void;

const stateListeners = new Set<EventCb<AppConfigSnapshot>>();
const taskListeners = new Set<EventCb<TaskUpdate>>();

const baseConfig: AppConfigSnapshot = {
  mode: "DryRun",
  active_provider: "gemini",
  planner_models: { gemini: "gemini-3.5-flash-lite" },
  vision_models: { gemini: "gemini-3.5-flash-lite" },
  prefer_fastest_text: true,
  smart_auto: true,
  key_status: { gemini: true, groq: true, nvidia_nim: false },
  secret_backend: "Windows Credential Manager",
};

const sampleHistory: HistoryEntry[] = [
  {
    timestamp_ms: 1_700_000_000_000,
    goal: "Open Notepad and type hello",
    mode: "Drive",
    status: "done",
    summary: "Typed greeting in Notepad.",
    steps: 3,
    total_ms: 2140,
    provider_model: "groq/openai/gpt-oss-120b ok 420ms",
  },
];

const pendingApproval: ApprovalPayload = {
  token: 42,
  action:
    "click button \"Send\" on message compose dialog with a very long subject line that must wrap cleanly across multiple lines without ever pushing the Cancel or Approve Action footer buttons out of view in the frameless approval card window",
  target:
    "brave.exe — Inbox (1,284 unread) - very-long-account-name@example-enterprise-domain.com - Gmail - Brave",
  reason: "this may send, delete, pay or confirm",
  timeout_secs: 60,
};

const ipcMocks = vi.hoisted(() => ({
  getAppState: vi.fn(),
  getTaskHistory: vi.fn(),
  getPendingApproval: vi.fn(),
  submitApproval: vi.fn(),
  getPendingAsk: vi.fn(),
  setActiveMode: vi.fn(),
  resizeCommandBar: vi.fn(),
  stopTask: vi.fn(),
  resumeTask: vi.fn(),
  closeCommandBar: vi.fn(),
  openSettings: vi.fn(),
  openCommandBar: vi.fn(),
  onStateChange: vi.fn(),
  onTaskUpdate: vi.fn(),
  onAskRequest: vi.fn(),
  onApprovalWarning: vi.fn(),
}));

vi.mock("../lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/ipc")>();
  return {
    ...actual,
    ipc: {
      ...actual.ipc,
      getAppState: ipcMocks.getAppState,
      getTaskHistory: ipcMocks.getTaskHistory,
      getPendingApproval: ipcMocks.getPendingApproval,
      submitApproval: ipcMocks.submitApproval,
      getPendingAsk: ipcMocks.getPendingAsk,
      setActiveMode: ipcMocks.setActiveMode,
      resizeCommandBar: ipcMocks.resizeCommandBar,
      stopTask: ipcMocks.stopTask,
      resumeTask: ipcMocks.resumeTask,
      closeCommandBar: ipcMocks.closeCommandBar,
      openSettings: ipcMocks.openSettings,
      openCommandBar: ipcMocks.openCommandBar,
      onStateChange: ipcMocks.onStateChange,
      onTaskUpdate: ipcMocks.onTaskUpdate,
      onAskRequest: ipcMocks.onAskRequest,
      onApprovalWarning: ipcMocks.onApprovalWarning,
    },
  };
});

describe("0VR1D3 UI layout, scroll, and safety tests", () => {
  let consoleErrorSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    stateListeners.clear();
    taskListeners.clear();
    consoleErrorSpy = vi.spyOn(console, "error").mockImplementation(() => {});

    ipcMocks.getAppState.mockResolvedValue(baseConfig);
    ipcMocks.getTaskHistory.mockResolvedValue(sampleHistory);
    ipcMocks.getPendingApproval.mockResolvedValue(pendingApproval);
    ipcMocks.submitApproval.mockResolvedValue("declined");
    ipcMocks.getPendingAsk.mockResolvedValue(null);
    ipcMocks.setActiveMode.mockResolvedValue(undefined);
    ipcMocks.resizeCommandBar.mockResolvedValue(undefined);
    ipcMocks.stopTask.mockResolvedValue(undefined);
    ipcMocks.resumeTask.mockResolvedValue(undefined);
    ipcMocks.closeCommandBar.mockResolvedValue(undefined);
    ipcMocks.openSettings.mockResolvedValue(undefined);
    ipcMocks.openCommandBar.mockResolvedValue(undefined);
    ipcMocks.onStateChange.mockImplementation(async (cb: EventCb<AppConfigSnapshot>) => {
      stateListeners.add(cb);
      return () => stateListeners.delete(cb);
    });
    ipcMocks.onTaskUpdate.mockImplementation(async (cb: EventCb<TaskUpdate>) => {
      taskListeners.add(cb);
      return () => taskListeners.delete(cb);
    });
    ipcMocks.onAskRequest.mockResolvedValue(() => {});
    ipcMocks.onApprovalWarning.mockResolvedValue(() => {});
  });

  afterEach(() => {
    consoleErrorSpy.mockRestore();
  });

  it("SettingsWindow has unblocked viewport scrolling and renders all 4 sections cleanly", async () => {
    render(<SettingsWindow />);

    const scroller = screen.getByTestId("settings-scroll-container");
    expect(scroller.className).toContain("overflow-y-auto");
    expect(scroller.className).toContain("h-screen");

    // Verify NO ancestor element traps SettingsWindow inside overflow-hidden.
    let node: HTMLElement | null = scroller.parentElement;
    while (node) {
      expect(node.className).not.toContain("overflow-hidden");
      expect(getComputedStyle(node).overflowY).not.toBe("hidden");
      node = node.parentElement;
    }

    // Verify all 4 sections per interface.md §7 render cleanly.
    expect(screen.getByText("Providers & API Keys")).toBeInTheDocument();
    expect(screen.getByText("Smart Auto (recommended)")).toBeInTheDocument();
    expect(screen.getByText("Suggest Best Models")).toBeInTheDocument();
    expect(screen.getByText("Voice & Hotkeys")).toBeInTheDocument();
    expect(screen.getByText("Safety & Blocked Apps")).toBeInTheDocument();
    expect(screen.getByText("Recipes & History")).toBeInTheDocument();

    await waitFor(() => {
      expect(screen.getByText("Open Notepad and type hello")).toBeInTheDocument();
    });
    expect(consoleErrorSpy).not.toHaveBeenCalled();
  });

  it("ApprovalCardWindow blocks Enter/Space approval, allows Escape cancel, and wraps long text", async () => {
    render(<ApprovalCardWindow />);

    const approveBtn = await screen.findByRole("button", { name: "Approve Action" });
    const cancelBtn = screen.getByRole("button", { name: "Cancel (Esc)" });
    await waitFor(() => expect(approveBtn).not.toBeDisabled());

    // Long action text wraps inside a scrollable details inset; buttons stay visible.
    const details = screen.getByTestId("approval-details");
    expect(details.className).toContain("overflow-y-auto");
    expect(details.className).toContain("max-h-40");
    expect(approveBtn).toBeVisible();
    expect(cancelBtn).toBeVisible();

    // Enter and Space on Approve MUST NOT send approval.
    approveBtn.focus();
    fireEvent.keyDown(approveBtn, { key: "Enter" });
    fireEvent.keyDown(approveBtn, { key: " " });
    fireEvent.click(approveBtn, { detail: 0 });
    expect(ipcMocks.submitApproval).not.toHaveBeenCalled();

    // Escape MUST send cancel (approved = false).
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(ipcMocks.submitApproval).toHaveBeenCalledWith(42, false, null);
    });
    expect(consoleErrorSpy).not.toHaveBeenCalled();
  });

  it("CommandBarWindow maps all 4 modes verbatim, highlights Drive in #FF7A45, and renders drawer feedback", async () => {
    const driveConfig: AppConfigSnapshot = { ...baseConfig, mode: "Drive" };
    ipcMocks.getAppState.mockResolvedValue(driveConfig);

    render(<CommandBarWindow />);

    const dryBtn = screen.getByRole("radio", { name: "Dry" });
    const guideBtn = screen.getByRole("radio", { name: "Guide" });
    const bgBtn = screen.getByRole("radio", { name: "Bg" });
    const driveBtn = screen.getByRole("radio", { name: "Drive" });

    expect(dryBtn).toHaveAttribute("title", "Mode: DryRun");
    expect(guideBtn).toHaveAttribute("title", "Mode: Guide");
    expect(bgBtn).toHaveAttribute("title", "Mode: Background");
    expect(driveBtn).toHaveAttribute("title", "Mode: Drive");

    await waitFor(() => {
      expect(driveBtn).toHaveAttribute("aria-checked", "true");
    });

    // Drive mode border and button use #FF7A45 (rgba(255, 122, 69, ...)).
    const shell = screen.getByTestId("command-bar-shell");
    expect(shell.getAttribute("style")).toContain("255, 122, 69");

    // Execution drawer scrolls smoothly and renders failure reason + timing telemetry.
    await waitFor(() => expect(taskListeners.size).toBeGreaterThan(0));
    act(() => {
      taskListeners.forEach((cb) =>
        cb({
          status: "failed",
          mode: "Drive",
          previous_step: "click combobox \"To\" in brave.exe",
          active_step: "FAILED: type \"user@example.com\" into combobox \"To\" in brave.exe. covered",
          summary: "three failures in a row: FAILED: covered",
          paused: false,
          metrics: {
            step: 3,
            observe_ms: 82,
            llm_ms: 410,
            total_ms: 520,
            attempt_summary: "groq/openai/gpt-oss-120b ok 410ms",
          },
        }),
      );
    });

    const drawer = await screen.findByTestId("command-bar-drawer");
    expect(drawer.className).toContain("overflow-y-auto");
    expect(drawer.className).toContain("max-h-48");
    expect(screen.getByText(/three failures in a row: FAILED: covered/)).toBeInTheDocument();
    expect(screen.getByText(/obs 82ms/)).toBeInTheDocument();
    expect(consoleErrorSpy).not.toHaveBeenCalled();
  });
});

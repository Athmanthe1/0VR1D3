import { getCurrentWindow } from "@tauri-apps/api/window";
import { motion } from "motion/react";
import { type PointerEvent, useEffect, useRef, useState } from "react";
import { MODE_OPTIONS, type Mode, type TaskUpdate, ipc } from "../lib/ipc";

export type VoiceOrbState =
  | "idle"
  | "listening"
  | "thinking"
  | "waiting_approval"
  | "paused"
  | "speaking";

interface VoiceOrbProps {
  mode?: Mode;
  taskUpdate?: TaskUpdate | null;
}

const STATE_OPACITY: Record<VoiceOrbState, number> = {
  idle: 0.35,
  listening: 1.0,
  thinking: 0.65,
  waiting_approval: 0.9,
  paused: 0.55,
  speaking: 0.85,
};

function deriveOrbState(taskUpdate: TaskUpdate | null | undefined): VoiceOrbState {
  if (!taskUpdate) return "idle";
  if (taskUpdate.paused || taskUpdate.status === "paused") return "paused";
  if (taskUpdate.status === "thinking") return "thinking";
  if (taskUpdate.status === "waiting_approval") return "waiting_approval";
  // done, stopped, failed, and idle all return the orb visuals calmly to idle.
  return "idle";
}

function deriveCaption(taskUpdate: TaskUpdate | null | undefined): string {
  if (!taskUpdate || taskUpdate.status === "idle") return "Click to type";
  if (taskUpdate.status === "stopped") {
    return taskUpdate.summary || "stopped by user";
  }
  if (taskUpdate.status === "done") {
    return taskUpdate.summary || "Done";
  }
  if (taskUpdate.status === "failed") {
    return taskUpdate.summary || "Task failed";
  }
  if (taskUpdate.paused || taskUpdate.status === "paused") {
    return "Paused · click orb";
  }
  if (taskUpdate.status === "waiting_approval") {
    return taskUpdate.active_step || "Waiting for approval";
  }
  return taskUpdate.active_step || "Thinking...";
}

export function VoiceOrb({ mode = "DryRun", taskUpdate = null }: VoiceOrbProps) {
  const [tilt, setTilt] = useState({ x: 0, y: 0 });
  const [showPausedActions, setShowPausedActions] = useState(false);
  const dragOrigin = useRef<{ x: number; y: number } | null>(null);
  const dragging = useRef(false);

  const state = deriveOrbState(taskUpdate);
  const isPaused = state === "paused";
  const accentOpacity = STATE_OPACITY[state];
  const modeMeta = MODE_OPTIONS.find((m) => m.value === mode) ?? MODE_OPTIONS[0];
  const caption = deriveCaption(taskUpdate);
  const metrics = taskUpdate?.metrics ?? null;

  useEffect(() => {
    if (!isPaused) {
      setShowPausedActions(false);
    }
  }, [isPaused]);

  function handlePointerDown(e: PointerEvent<HTMLButtonElement>) {
    if (e.button !== 0) return;
    dragOrigin.current = { x: e.screenX, y: e.screenY };
    dragging.current = false;
  }

  function handlePointerMove(e: PointerEvent<HTMLButtonElement>) {
    const rect = e.currentTarget.getBoundingClientRect();
    const nx = (e.clientX - rect.left) / rect.width - 0.5;
    const ny = (e.clientY - rect.top) / rect.height - 0.5;
    setTilt({ x: ny * -10, y: nx * 10 });

    if (dragOrigin.current && !dragging.current && (e.buttons & 1) === 1) {
      const dx = Math.abs(e.screenX - dragOrigin.current.x);
      const dy = Math.abs(e.screenY - dragOrigin.current.y);
      if (dx > 4 || dy > 4) {
        dragging.current = true;
        void getCurrentWindow().startDragging();
      }
    }
  }

  function handleOrbClick() {
    if (isPaused) {
      setShowPausedActions((prev) => !prev);
      return;
    }
    void ipc.toggleCommandBar().catch((err) => {
      console.error("[0VR1D3] open/toggle command bar failed:", err);
    });
  }

  function openSettingsSafe() {
    void ipc.openSettings().catch((err) => {
      console.error("[0VR1D3] open settings failed:", err);
    });
  }

  function handlePointerUp() {
    if (!dragging.current && dragOrigin.current) {
      handleOrbClick();
    }
    dragOrigin.current = null;
    dragging.current = false;
  }

  function handlePointerLeave() {
    setTilt({ x: 0, y: 0 });
    dragOrigin.current = null;
    dragging.current = false;
  }

  return (
    <div
      className="group relative flex h-full w-full flex-col items-center justify-center gap-1.5 overflow-hidden px-2 select-none"
      data-state={state}
    >
      {/* Subtle hover-only settings trigger */}
      <button
        type="button"
        onClick={openSettingsSafe}
        title="Open Settings"
        aria-label="Open Settings"
        className="absolute top-2 right-5 flex h-6 w-6 items-center justify-center rounded-full border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-secondary)] opacity-0 transition-opacity duration-150 group-hover:opacity-100 hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] focus-visible:opacity-100 focus-visible:outline-2 focus-visible:outline-[var(--accent-primary)]"
      >
        <svg viewBox="0 0 16 16" className="h-3.5 w-3.5" fill="none" stroke="currentColor" strokeWidth="1.4">
          <circle cx="8" cy="8" r="2.2" />
          <path d="M8 2.2v1.4M8 12.4v1.4M2.2 8h1.4M12.4 8h1.4M3.9 3.9l1 1M11.1 11.1l1 1M12.1 3.9l-1 1M4.9 11.1l-1 1" strokeLinecap="round" />
        </svg>
      </button>

      {/* 64px Matte Sphere (SVG + CSS + motion) */}
      <motion.button
        type="button"
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerUp}
        onPointerLeave={handlePointerLeave}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            handleOrbClick();
          }
        }}
        animate={{ rotateX: tilt.x, rotateY: tilt.y }}
        transition={{ type: "spring", stiffness: 260, damping: 24 }}
        aria-label={`0VR1D3 orb (${modeMeta.eyebrow}, ${state}). ${isPaused ? "Click for Resume or Stop." : "Click to open Command Bar."}`}
        className="relative flex h-16 w-16 shrink-0 cursor-pointer items-center justify-center rounded-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--accent-primary)]"
        style={{ perspective: 240 }}
      >
        <svg
          viewBox="0 0 64 64"
          className={`h-16 w-16 ${state === "idle" ? "orb-breathe" : ""}`}
          aria-hidden="true"
        >
          <defs>
            <radialGradient id="ovr1d3-sphere" cx="38%" cy="32%" r="68%">
              <stop offset="0%" stopColor="#26262b" />
              <stop offset="55%" stopColor="#161619" />
              <stop offset="100%" stopColor="#0f0f11" />
            </radialGradient>
            <radialGradient id="ovr1d3-core" cx="50%" cy="50%" r="50%">
              <stop offset="0%" stopColor="#ff7a45" stopOpacity={accentOpacity} />
              <stop offset="65%" stopColor="#ff7a45" stopOpacity={accentOpacity * 0.25} />
              <stop offset="100%" stopColor="#ff7a45" stopOpacity="0" />
            </radialGradient>
          </defs>

          <circle
            cx="32"
            cy="32"
            r="30.5"
            fill="url(#ovr1d3-sphere)"
            stroke="rgba(255,255,255,0.10)"
            strokeWidth="1"
          />

          <circle cx="32" cy="32" r="22" fill="url(#ovr1d3-core)" />

          {state === "thinking" ? (
            <circle
              cx="32"
              cy="32"
              r="30.5"
              fill="none"
              stroke="#ff7a45"
              strokeOpacity={accentOpacity}
              strokeWidth="1.5"
              strokeDasharray="38 154"
              strokeLinecap="round"
              className="orb-spin"
              style={{ transformOrigin: "32px 32px" }}
            />
          ) : state === "paused" ? (
            <circle
              cx="32"
              cy="32"
              r="30.5"
              fill="none"
              stroke="#ff7a45"
              strokeOpacity={accentOpacity}
              strokeWidth="1.4"
              strokeDasharray="6 6"
              strokeLinecap="round"
            />
          ) : (
            <circle
              cx="32"
              cy="32"
              r="30.5"
              fill="none"
              stroke="#ff7a45"
              strokeOpacity={accentOpacity}
              strokeWidth={mode === "Drive" || state === "waiting_approval" ? "1.6" : "1"}
            />
          )}

          <circle
            cx="32"
            cy="32"
            r="3.2"
            fill="#ff7a45"
            fillOpacity={Math.max(0.55, accentOpacity)}
          />
        </svg>
      </motion.button>

      {/* Paused quick-actions pill vs live HUD status pill */}
      {isPaused && showPausedActions ? (
        <div className="flex items-center gap-1.5 rounded-full border border-[rgba(255,122,69,0.45)] bg-[var(--bg-surface)]/95 px-2 py-1">
          <button
            type="button"
            onClick={() => {
              setShowPausedActions(false);
              void ipc.resumeTask();
            }}
            className="rounded-full bg-[var(--accent-primary)] px-2.5 py-0.5 text-[10px] font-semibold text-zinc-950 hover:opacity-90"
          >
            Resume
          </button>
          <button
            type="button"
            onClick={() => {
              setShowPausedActions(false);
              void ipc.stopTask();
            }}
            className="rounded-full border border-[var(--border-hairline)] bg-[var(--bg-canvas)] px-2.5 py-0.5 text-[10px] font-medium text-[var(--text-primary)] hover:bg-[var(--bg-hover)]"
          >
            Stop
          </button>
        </div>
      ) : (
        <div className="flex w-full max-w-[164px] flex-col items-center rounded-xl border border-[var(--border-hairline)] bg-[var(--bg-surface)]/95 px-2.5 py-1 text-center leading-tight">
          <span
            className="font-mono-code text-[9px] font-medium tracking-wider"
            style={{
              color:
                mode === "Drive" || state === "waiting_approval"
                  ? "var(--accent-primary)"
                  : "var(--text-secondary)",
            }}
          >
            {modeMeta.eyebrow}
          </span>
          <span
            title={caption}
            className="w-full truncate text-[10px]"
            style={{
              color:
                taskUpdate?.status === "failed"
                  ? "#fda4af"
                  : state === "idle"
                    ? "var(--text-muted)"
                    : "var(--text-primary)",
            }}
          >
            {caption}
          </span>
          {metrics && (
            <span className="font-mono-code w-full truncate text-[9px] text-[var(--text-muted)]">
              observe {metrics.observe_ms}ms · llm {metrics.llm_ms}ms
            </span>
          )}
        </div>
      )}
    </div>
  );
}

import { getCurrentWindow } from "@tauri-apps/api/window";
import { motion } from "motion/react";
import { type PointerEvent, useRef, useState } from "react";
import { MODE_OPTIONS, type Mode, ipc } from "../lib/ipc";

export type VoiceOrbState = "idle" | "listening" | "thinking" | "speaking";

interface VoiceOrbProps {
  state?: VoiceOrbState;
  mode?: Mode;
}

const STATE_OPACITY: Record<VoiceOrbState, number> = {
  idle: 0.35,
  listening: 1.0,
  thinking: 0.65,
  speaking: 0.85,
};

const STATE_CAPTION: Record<VoiceOrbState, string> = {
  idle: "Click to type",
  listening: "Listening...",
  thinking: "Thinking...",
  speaking: "Speaking...",
};

export function VoiceOrb({ state = "idle", mode = "DryRun" }: VoiceOrbProps) {
  const [tilt, setTilt] = useState({ x: 0, y: 0 });
  const dragOrigin = useRef<{ x: number; y: number } | null>(null);
  const dragging = useRef(false);

  const accentOpacity = STATE_OPACITY[state];
  const modeMeta = MODE_OPTIONS.find((m) => m.value === mode) ?? MODE_OPTIONS[0];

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

  function openCommandBarSafe() {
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
      openCommandBarSafe();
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
      className="group relative flex h-full w-full flex-col items-center justify-center gap-2 select-none"
      data-state={state}
    >
      {/* Subtle hover-only settings trigger */}
      <button
        type="button"
        onClick={openSettingsSafe}
        title="Open Settings"
        aria-label="Open Settings"
        className="absolute top-2.5 right-6 flex h-6 w-6 items-center justify-center rounded-full border border-[var(--border-hairline)] bg-[var(--bg-surface)] text-[var(--text-secondary)] opacity-0 transition-opacity duration-150 group-hover:opacity-100 hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] focus-visible:opacity-100 focus-visible:outline-2 focus-visible:outline-[var(--accent-primary)]"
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
            openCommandBarSafe();
          }
        }}
        animate={{ rotateX: tilt.x, rotateY: tilt.y }}
        transition={{ type: "spring", stiffness: 260, damping: 24 }}
        aria-label={`0VR1D3 orb (${modeMeta.eyebrow}, ${state}). Click to open Command Bar.`}
        className="relative flex h-16 w-16 cursor-pointer items-center justify-center rounded-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--accent-primary)]"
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
          ) : (
            <circle
              cx="32"
              cy="32"
              r="30.5"
              fill="none"
              stroke="#ff7a45"
              strokeOpacity={accentOpacity}
              strokeWidth={mode === "Drive" ? "1.6" : "1"}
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

      {/* Compact status pill */}
      <div className="flex flex-col items-center rounded-full border border-[var(--border-hairline)] bg-[var(--bg-surface)]/95 px-2.5 py-0.5 text-center leading-tight">
        <span
          className="font-mono-code text-[10px] font-medium tracking-wider"
          style={{
            color: mode === "Drive" ? "var(--accent-primary)" : "var(--text-secondary)",
          }}
        >
          {modeMeta.eyebrow}
        </span>
        <span className="text-[11px] text-[var(--text-muted)]">
          {STATE_CAPTION[state]}
        </span>
      </div>
    </div>
  );
}

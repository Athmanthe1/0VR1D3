export type VoiceOrbState = "idle" | "listening" | "working" | "paused";

interface VoiceOrbProps {
  state?: VoiceOrbState;
}

export function VoiceOrb({ state = "idle" }: VoiceOrbProps) {
  return (
    <div
      data-tauri-drag-region
      data-state={state}
      role="status"
      aria-label={`0VR1D3 ${state}`}
      className="flex h-36 w-36 cursor-grab items-center justify-center rounded-full bg-transparent select-none active:cursor-grabbing"
    >
      <svg
        viewBox="0 0 144 144"
        className="pointer-events-none h-full w-full"
        aria-hidden="true"
      >
        <defs>
          <radialGradient id="ovr1d3-matte-core" cx="42%" cy="38%" r="62%">
            <stop offset="0%" stopColor="#1b1b1f" />
            <stop offset="55%" stopColor="#0f0f11" />
            <stop offset="100%" stopColor="#09090b" />
          </radialGradient>
        </defs>
        <circle
          cx="72"
          cy="72"
          r="64"
          fill="none"
          stroke="#ff7a45"
          strokeWidth="2.5"
          strokeOpacity="0.92"
        />
        <circle
          cx="72"
          cy="72"
          r="58"
          fill="url(#ovr1d3-matte-core)"
          stroke="#27272c"
          strokeWidth="1"
        />
        <circle
          cx="72"
          cy="72"
          r="46"
          fill="none"
          stroke="#ff7a45"
          strokeWidth="1"
          strokeOpacity="0.22"
        />
        <circle cx="72" cy="72" r="3" fill="#ff7a45" fillOpacity="0.85" />
      </svg>
    </div>
  );
}

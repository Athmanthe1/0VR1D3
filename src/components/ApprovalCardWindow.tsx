import { useEffect, useRef, useState } from "react";
import { type ApprovalPayload, formatError, ipc } from "../lib/ipc";

const TOTAL_MS = 60_000;

export function ApprovalCardWindow() {
  const [payload, setPayload] = useState<ApprovalPayload | null>(null);
  const [remainingMs, setRemainingMs] = useState<number>(TOTAL_MS);
  const [warning, setWarning] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const approveBtnRef = useRef<HTMLButtonElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    // Never auto-focus Approve; focus the passive card container instead.
    cardRef.current?.focus();

    let mounted = true;
    void ipc.getPendingApproval().then((info) => {
      if (!mounted) return;
      if (info) {
        setPayload(info);
        setRemainingMs(Math.max(0, info.timeout_secs * 1000));
      }
    });

    const unlistenWarning = ipc.onApprovalWarning((msg) => {
      if (mounted) {
        setWarning(msg);
        setBusy(false);
      }
    });

    return () => {
      mounted = false;
      void unlistenWarning.then((u) => u());
    };
  }, []);

  // Visual 60s countdown (Rust independently enforces the real 60s auto-decline).
  useEffect(() => {
    if (!payload) return;
    const deadline = Date.now() + payload.timeout_secs * 1000;
    const timer = window.setInterval(() => {
      const left = Math.max(0, deadline - Date.now());
      setRemainingMs(left);
      if (left === 0) {
        window.clearInterval(timer);
      }
    }, 100);
    return () => window.clearInterval(timer);
  }, [payload]);

  // Esc immediately declines; Enter/Space must NEVER approve.
  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape") {
        e.preventDefault();
        if (payload && !busy) {
          setBusy(true);
          void ipc.submitApproval(payload.token, false, null).catch(() => {});
        }
        return;
      }
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        e.stopPropagation();
      }
    }
    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [payload, busy]);

  async function handleCancel() {
    if (!payload || busy) return;
    setBusy(true);
    try {
      await ipc.submitApproval(payload.token, false, null);
    } catch (err) {
      setWarning(formatError(err));
      setBusy(false);
    }
  }

  async function handleApproveClick(detail: number) {
    if (!payload || busy) return;
    // Defense-in-depth UI check: keyboard-synthesized clicks have detail === 0.
    // Rust independently verifies the physical mouse hook regardless of frontend state.
    if (detail === 0) {
      setWarning("Keyboard activation disabled. Use a physical mouse click.");
      return;
    }

    const rect = approveBtnRef.current?.getBoundingClientRect();
    const buttonRect = rect
      ? {
          x: rect.x,
          y: rect.y,
          w: rect.width,
          h: rect.height,
          device_pixel_ratio: window.devicePixelRatio || 1,
        }
      : null;

    setBusy(true);
    setWarning(null);
    try {
      await ipc.submitApproval(payload.token, true, buttonRect);
    } catch (err) {
      // Keep the card open if Rust rejected a synthetic, stale, or out-of-bounds click.
      setWarning(formatError(err));
      setBusy(false);
    }
  }

  const totalForBar = (payload?.timeout_secs ?? 60) * 1000;
  const pct = Math.max(0, Math.min(100, (remainingMs / totalForBar) * 100));
  const secsLeft = Math.ceil(remainingMs / 1000);

  return (
    <div className="flex h-full w-full items-center justify-center bg-transparent p-1">
      <div
        ref={cardRef}
        tabIndex={-1}
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="ovr1d3-approval-title"
        className="flex max-h-full w-[412px] flex-col overflow-hidden rounded-xl border bg-[var(--bg-surface)] outline-none"
        style={{ borderColor: "rgba(255, 122, 69, 0.45)" }}
      >
        {/* Top 3px linear 60s countdown bar */}
        <div className="h-[3px] w-full shrink-0 bg-[var(--bg-canvas)]">
          <div
            className="h-full bg-[var(--accent-primary)] transition-[width] duration-100 ease-linear"
            style={{ width: `${pct}%` }}
          />
        </div>

        <div className="flex min-h-0 flex-1 flex-col p-4">
          {/* Header: Warning icon + title + HIGH RISK pill + countdown */}
          <div className="flex shrink-0 items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <span
                aria-hidden="true"
                className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full"
                style={{
                  backgroundColor: "rgba(225, 29, 72, 0.16)",
                  color: "var(--danger-matte)",
                }}
              >
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2.4"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <path d="M12 9v4" />
                  <path d="M12 17h.01" />
                  <path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z" />
                </svg>
              </span>
              <h1
                id="ovr1d3-approval-title"
                className="text-[14px] font-semibold tracking-[-0.01em] text-[var(--text-primary)]"
              >
                Approval Required
              </h1>
              <span
                className="font-mono-code rounded px-1.5 py-0.5 text-[10px] font-semibold tracking-wider text-white"
                style={{ backgroundColor: "var(--danger-matte)" }}
              >
                HIGH RISK
              </span>
            </div>
            <span className="font-mono-code text-[11px] tabular-nums text-[var(--text-secondary)]">
              {secsLeft}s
            </span>
          </div>

          {/* Scrollable details inset so footer buttons are never pushed off-screen */}
          <div
            data-testid="approval-details"
            className="matte-scroll mt-3 max-h-40 min-h-0 flex-1 space-y-2 overflow-y-auto rounded-lg border border-[var(--border-hairline)] bg-[var(--bg-canvas)] p-3 text-[12px]"
          >
            <div className="grid grid-cols-[54px_1fr] gap-2">
              <span className="text-[var(--text-muted)]">Action</span>
              <span className="min-w-0 break-words font-medium text-[var(--text-primary)]">
                {payload?.action ?? "Loading pending action..."}
              </span>
            </div>
            <div className="grid grid-cols-[54px_1fr] gap-2">
              <span className="text-[var(--text-muted)]">Target</span>
              <span className="min-w-0 break-words text-[var(--text-secondary)]">
                {payload?.target ?? "Active window"}
              </span>
            </div>
            <div className="grid grid-cols-[54px_1fr] gap-2">
              <span className="text-[var(--text-muted)]">Reason</span>
              <span className="min-w-0 break-words text-[var(--text-secondary)]">
                {payload?.reason ?? "Safety policy requires physical confirmation"}
              </span>
            </div>
          </div>

          {/* Rejection warning when Rust blocks a synthetic/stale click */}
          {warning && (
            <p className="mt-2.5 shrink-0 break-words text-[11px] text-[#fda4af]" role="status">
              {warning}
            </p>
          )}

          {/* Footer: physical click only; Enter/Space disabled */}
          <div className="mt-4 flex shrink-0 items-center justify-end gap-2">
            <button
              type="button"
              onClick={() => void handleCancel()}
              disabled={!payload || busy}
              className="rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-1.5 text-[12px] font-medium text-zinc-300 transition-colors hover:bg-zinc-800 focus-visible:outline-1 focus-visible:outline-[var(--accent-primary)] disabled:opacity-50"
            >
              Cancel (Esc)
            </button>
            <button
              ref={approveBtnRef}
              type="button"
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  e.stopPropagation();
                }
              }}
              onClick={(e) => void handleApproveClick(e.detail)}
              disabled={!payload || busy}
              className="rounded-lg bg-[#FF7A45] px-3.5 py-1.5 text-[12px] font-semibold text-zinc-950 transition-opacity hover:opacity-90 disabled:opacity-50"
            >
              Approve Action
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

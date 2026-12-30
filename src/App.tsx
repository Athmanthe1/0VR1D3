import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { useEffect, useState } from "react";
import { ApprovalCardWindow } from "./components/ApprovalCardWindow";
import { CommandBarWindow } from "./components/CommandBarWindow";
import { SettingsWindow } from "./components/SettingsWindow";
import { VoiceOrb } from "./components/VoiceOrb";
import { type Mode, ipc } from "./lib/ipc";

function getWindowLabel(): string {
  try {
    return getCurrentWebviewWindow().label;
  } catch {
    return "OrbWindow";
  }
}

export function App() {
  const [label] = useState<string>(() => getWindowLabel());
  const [mode, setMode] = useState<Mode>("DryRun");

  useEffect(() => {
    if (label !== "OrbWindow") return;
    let mounted = true;
    void ipc.getAppState().then((snap) => {
      if (mounted) setMode(snap.mode);
    });
    const unlistenPromise = ipc.onStateChange((snap) => {
      if (mounted) setMode(snap.mode);
    });
    return () => {
      mounted = false;
      void unlistenPromise.then((u) => u());
    };
  }, [label]);

  if (label === "ApprovalCardWindow") {
    return <ApprovalCardWindow />;
  }
  if (label === "CommandBarWindow") {
    return <CommandBarWindow />;
  }
  if (label === "SettingsWindow") {
    return <SettingsWindow />;
  }

  return (
    <main className="flex h-full w-full items-center justify-center bg-transparent">
      <VoiceOrb mode={mode} />
    </main>
  );
}

import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { useEffect, useState } from "react";
import { ApprovalCardWindow } from "./components/ApprovalCardWindow";
import { CommandBarWindow } from "./components/CommandBarWindow";
import { SettingsWindow } from "./components/SettingsWindow";
import { VoiceOrb } from "./components/VoiceOrb";
import { type Mode, type TaskUpdate, ipc } from "./lib/ipc";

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
  const [taskUpdate, setTaskUpdate] = useState<TaskUpdate | null>(null);

  useEffect(() => {
    if (label !== "OrbWindow") return;
    let mounted = true;
    void ipc.getAppState().then((snap) => {
      if (mounted) setMode(snap.mode);
    });
    const unlistenState = ipc.onStateChange((snap) => {
      if (mounted) setMode(snap.mode);
    });
    const unlistenTask = ipc.onTaskUpdate((update) => {
      if (mounted) {
        setTaskUpdate(update);
        setMode(update.mode);
      }
    });
    return () => {
      mounted = false;
      void unlistenState.then((u) => u());
      void unlistenTask.then((u) => u());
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
      <VoiceOrb mode={mode} taskUpdate={taskUpdate} />
    </main>
  );
}

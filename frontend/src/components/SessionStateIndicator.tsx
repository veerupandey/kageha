import { useSessionTruth } from "../lib/sessionTruth";
import { useEffect } from "react";
import { useAppStore } from "../store";

export function SessionStateIndicator({ sessionId }: { sessionId: string | null }) {
  const snapshot = useSessionTruth(sessionId);
  useEffect(() => {
    if (snapshot.status !== "current" || !snapshot.data?.selected_target || !sessionId ||
        typeof useAppStore.getState !== "function") return;
    const state = useAppStore.getState();
    if (state.sessionId !== sessionId || state.executionTargetPending) return;
    const target = snapshot.data.selected_target;
    const machineActive = target === "machine";
    const remoteActive = target === "remote";
    const remoteHostId = remoteActive ? snapshot.data.remote_host_id || state.remoteHostId : "";
    const run = state.runs[sessionId];
    if (
      state.machineActive === machineActive &&
      state.remoteActive === remoteActive &&
      state.remoteHostId === remoteHostId &&
      (!run || (run.machineActive === machineActive && run.remoteActive === remoteActive && run.remoteHostId === remoteHostId))
    ) {
      return;
    }
    const fields = { machineActive, remoteActive, remoteHostId };
    useAppStore.setState({ ...fields, runs: run ? {
      ...state.runs, [sessionId]: { ...run, ...fields },
    } : state.runs });
  }, [snapshot, sessionId]);
  return null;
}

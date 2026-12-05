import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import type { PersonalDelivery, ToolCard } from "../api/types";
import type { InboxFile } from "./workInbox";

export type SavedTaskResult = {
  session_id: string;
  turn_id: string;
  status: string;
  objective: string;
  response: string | null;
  files: InboxFile[];
  sources: Array<{ title: string; url: string }>;
  unconfirmed_action?: ToolCard | null;
  failure: { cause: string | null; code: string | null };
  scheduled_email?: { state: string; reason: string | null } | null;
  personal_delivery?: PersonalDelivery;
};

export function useTaskReview(session: string | null, turn: string | undefined, changeKey?: string) {
  const key = session && turn ? JSON.stringify([session, turn]) : null;
  const [version, setVersion] = useState(0);
  const [record, setRecord] = useState<{
    key: string; result?: SavedTaskResult; error?: boolean; version: number; changeKey?: string;
  }>();
  const refresh = useCallback(() => setVersion(value => value + 1), []);

  useEffect(() => {
    if (!session || !turn || !key) return;
    const controller = new AbortController();
    const path = `/api/sessions/${encodeURIComponent(session)}/turns/${encodeURIComponent(turn)}`;
    void api<SavedTaskResult>(path, {
      cache: "no-store", signal: AbortSignal.any([controller.signal, AbortSignal.timeout(6000)]),
    }).then(result => {
      if (controller.signal.aborted) return;
      if (result.session_id !== session || result.turn_id !== turn ||
          !Array.isArray(result.files) || !Array.isArray(result.sources)) throw Error("Incomplete saved result");
      setRecord({ key, result, version, changeKey });
    }).catch(() => {
      if (!controller.signal.aborted) setRecord(old => ({
        key, result: old?.key === key ? old.result : undefined, error: true, version, changeKey,
      }));
    });
    return () => controller.abort();
  }, [session, turn, key, version, changeKey]);

  const current = key && record?.key === key ? record : undefined;
  return { result: current?.result, error: current?.error, refresh,
    loading: Boolean(key && (!current || current.version !== version || current.changeKey !== changeKey)) };
}

import { useEffect, useState } from "react";
import { api } from "../api/client";
import { inboxDeliveryLabel, readWorkInbox, type InboxTarget } from "./workInbox";

type Visit = { status: "checking" | "match" | "missing" | "unavailable"; delivery?: string };

export function useInboxVisit(sessionId: string | null, target: InboxTarget | null | undefined): Visit | null {
  const { kind, id, turn } = target ?? {};
  const key = sessionId && kind && id && turn ? JSON.stringify([sessionId, kind, id, turn]) : null;
  const [checked, setChecked] = useState<{ key: string; visit: Visit }>();

  useEffect(() => {
    if (!key) return;
    const controller = new AbortController();
    let current = true;
    const timeout = window.setTimeout(() => controller.abort(), 10_000);
    const exact = kind === "question" || kind === "result"
      ? api<{ current: boolean }>(`/api/sessions/${encodeURIComponent(sessionId!)}/handoff?` +
        new URLSearchParams({ check: "1", turn: turn!, workItem: id!, focus: kind }), { signal: controller.signal })
        .then(result => {
          if (current && result.current) setChecked({ key, visit: { status: "match" } });
          return result;
        }).catch(() => null)
      : Promise.resolve(null);
    void Promise.all([readWorkInbox(controller.signal).catch(() => null), exact]).then(([snapshot, exactTarget]) => {
      if (!current) return;
      const matches = (entry: { id: string; session: string; turn?: string }) =>
        entry.id === id && entry.session === sessionId && entry.turn === turn;
      if (kind === "result") {
        const result = snapshot?.results.find(matches);
        const label = inboxDeliveryLabel(result?.channel, result?.delivery);
        const delivery = label && result?.channel === "imessage" && !snapshot?.phone_available
          ? `${label} (last recorded)` : label;
        setChecked({ key, visit: { status: result || exactTarget?.current ? "match" : snapshot || exactTarget ? "missing" : "unavailable", delivery: delivery ?? undefined } });
      } else {
        const matched = snapshot?.attention.some(entry => entry.kind === kind && matches(entry));
        setChecked({ key, visit: { status: matched || exactTarget?.current ? "match" : snapshot || exactTarget ? "missing" : "unavailable" } });
      }
    }).catch(() => {
      if (current) setChecked({ key, visit: { status: "unavailable" } });
    }).finally(() => window.clearTimeout(timeout));
    return () => {
      current = false;
      window.clearTimeout(timeout);
      controller.abort();
    };
  }, [key, kind, id, turn, sessionId]);

  return key ? checked?.key === key ? checked.visit : { status: "checking" } : null;
}

import { useEffect, useState } from "react";
import { InboxAccessError, readWorkInbox, type InboxSnapshot } from "./workInbox";

export function useWorkInbox(enabled: boolean) {
  const [snapshot, setSnapshot] = useState<InboxSnapshot>();
  const [unavailable, setUnavailable] = useState(false);
  const [refreshKey, setRefreshKey] = useState(0);

  useEffect(() => {
    if (!enabled) {
      setSnapshot(undefined);
      setUnavailable(false);
      return;
    }
    let active: AbortController | null = null;
    const load = async () => {
      if (active || document.hidden) return;
      const request = new AbortController();
      active = request;
      const timeout = window.setTimeout(() => request.abort(), 10_000);
      try {
        const data = await readWorkInbox(request.signal);
        if (active !== request) return;
        setSnapshot(data);
        setUnavailable(false);
      } catch (error) {
        if (active !== request) return;
        if (error instanceof InboxAccessError) setSnapshot(undefined);
        setUnavailable(true);
      } finally {
        window.clearTimeout(timeout);
        if (active === request) active = null;
      }
    };
    void load();
    const timer = window.setInterval(() => void load(), 15_000);
    window.addEventListener("focus", load);
    document.addEventListener("visibilitychange", load);
    return () => {
      const request = active;
      active = null;
      request?.abort();
      window.clearInterval(timer);
      window.removeEventListener("focus", load);
      document.removeEventListener("visibilitychange", load);
    };
  }, [enabled, refreshKey]);

  return { snapshot: enabled ? snapshot : undefined, unavailable: enabled && unavailable, refresh: () => setRefreshKey(key => key + 1) };
}

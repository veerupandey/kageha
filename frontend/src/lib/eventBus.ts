import type { GlobalEventEnvelope } from "./types";

type GlobalEventListener = (event: GlobalEventEnvelope) => void;

/** One persistent SSE connection to `GET /api/events`. */
class GlobalEventBus {
  private source: EventSource | null = null;
  private cursor = 0;
  private stopped = true;
  private retryDelayMs = 1000;
  private retryTimer: number | null = null;
  private listeners = new Set<GlobalEventListener>();

  start(initialSeq = 0) {
    if (!this.stopped) return;
    this.cursor = initialSeq;
    this.stopped = false;
    this.connect();
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", this.handleVisibility);
    }
  }

  stop() {
    this.stopped = true;
    if (this.retryTimer !== null) {
      window.clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    this.source?.close();
    this.source = null;
    if (typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", this.handleVisibility);
    }
  }

  subscribe(listener: GlobalEventListener): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private handleVisibility = () => {
    if (document.visibilityState === "visible" && !this.stopped && !this.source) {
      this.retryDelayMs = 1000;
      if (this.retryTimer !== null) window.clearTimeout(this.retryTimer);
      this.retryTimer = null;
      this.connect();
    }
  };

  private connect() {
    if (this.stopped || typeof EventSource === "undefined") return;
    this.source?.close();
    const requested = this.cursor;
    const url = `/api/events?after=${requested}`;
    const es = new EventSource(url, { withCredentials: true });
    this.source = es;

    const publish = (event: GlobalEventEnvelope) => {
      for (const listener of this.listeners) listener(event);
    };

    const handleEvent = (ev: MessageEvent<string>) => {
      if (this.source !== es) return;
      this.retryDelayMs = 1000;
      let event: GlobalEventEnvelope;
      try {
        const payload = JSON.parse(ev.data) as GlobalEventEnvelope;
        event = { ...payload, kind: payload.kind ?? ev.type };
      } catch {
        return;
      }
      if (!Number.isSafeInteger(event.seq)) return;
      if (event.kind === "ready") {
        // Server replays missed events before `ready` and sets `resync: true`
        // when the requested cursor fell outside the replay window or after a restart.
        const serverResync = Boolean((event as GlobalEventEnvelope & { resync?: boolean }).resync);
        if (serverResync || event.seq < requested || event.seq - requested > 256) {
          this.cursor = event.seq;
          publish({ seq: event.seq, kind: "resync" });
        } else {
          this.cursor = Math.max(this.cursor, event.seq);
        }
        return;
      }
      if (event.seq <= this.cursor) return;
      if (event.seq > this.cursor + 1) publish({ seq: event.seq, kind: "resync" });
      this.cursor = event.seq;
      publish(event);
    };

    const kinds = [
      "ready",
      "sessions_changed",
      "session_updated",
      "approval_changed",
      "artifact_changed",
      "job_changed",
      "notification",
      "config_changed",
    ];
    for (const kind of kinds) {
      es.addEventListener(kind, handleEvent as EventListener);
    }

    es.onerror = () => {
      es.close();
      if (this.source !== es || this.stopped) return;
      this.source = null;
      const delay = this.retryDelayMs;
      this.retryDelayMs = Math.min(this.retryDelayMs * 2, 15_000);
      this.retryTimer = window.setTimeout(() => {
        this.retryTimer = null;
        this.connect();
      }, delay);
    };
  }
}

export const globalEventBus = new GlobalEventBus();

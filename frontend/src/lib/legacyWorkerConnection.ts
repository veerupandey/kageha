import { api } from "../api/client";
import type { DurableJob } from "../components/DurableJobs";

type PollUpdate =
  | { jobs: DurableJob[] }
  | { error: string };
const terminal = new Set(["succeeded", "failed", "cancelled"]);
const online = () => navigator.onLine !== false;

/** One bounded polling transport owned by the session's worker projection. */
export class LegacyWorkerPoller {
  private timer?: ReturnType<typeof setTimeout>;
  private request?: AbortController;
  private failures = 0;
  private refreshPending = false;
  private announced = new Set<string>();
  private stopped = false;
  private active = false;
  private readonly sessionId: string;
  private readonly publish: (update: PollUpdate) => void;
  constructor(
    sessionId: string,
    publish: (update: PollUpdate) => void,
  ) {
    this.sessionId = sessionId;
    this.publish = publish;
    window.addEventListener("online", this.wake);
    window.addEventListener("offline", this.offline);
    window.addEventListener("focus", this.wake);
    document.addEventListener("visibilitychange", this.visibility);
    this.wake();
  }
  private visibility = () => { if (!document.hidden) this.wake(); };
  private offline = () => {
    clearTimeout(this.timer);
    this.timer = undefined;
    // Release the old read immediately. Some transports do not settle their
    // aborted promise promptly; they must not hold up the online event.
    this.request?.abort();
    this.request = undefined;
    this.publish({ error: "You’re offline. Worker updates will resume when connected." });
  };
  private wake = () => {
    clearTimeout(this.timer);
    this.timer = undefined;
    if (!this.request) void this.load();
  };
  refresh(ids: string[]) {
    if (!ids.some(id => !this.announced.has(id))) return;
    ids.forEach(id => this.announced.add(id));
    if (this.failures && this.timer !== undefined) return;
    if (this.request) this.refreshPending = true;
    else this.wake();
  }
  private async load() {
    if (this.stopped || !online()) return;
    const request = new AbortController();
    this.request = request;
    try {
      const data = await api<{ jobs: DurableJob[] }>(
        `/api/jobs?session_id=${encodeURIComponent(this.sessionId)}&limit=1000&view=ui`, { signal: request.signal });
      if (request.signal.aborted) return;
      // A truncated/proxy response must not masquerade as an empty task.
      if (!data || !Array.isArray(data.jobs)) throw new Error("Worker update was incomplete. Retrying…");
      this.failures = 0;
      this.active = data.jobs.some(job => Boolean(job?.state) && !terminal.has(job.state));
      this.publish({ jobs: data.jobs });
    } catch (error) {
      if (request.signal.aborted) return;
      this.failures += 1;
      this.publish({ error: error instanceof Error ? error.message : "Background work unavailable" });
    } finally {
      const current = this.request === request;
      if (current) this.request = undefined;
      if (current && !request.signal.aborted && !this.stopped && online()) {
        const delay = document.hidden ? 30_000 : this.failures
          ? Math.min(30_000, 2000 * 2 ** Math.min(this.failures - 1, 4)) : this.active ? 2000 : 10_000;
        this.timer = setTimeout(() => {
          this.timer = undefined;
          void this.load();
        }, this.refreshPending && !this.failures ? 0 : delay);
        this.refreshPending = false;
      }
    }
  }
  stop() {
    this.stopped = true;
    this.request?.abort();
    clearTimeout(this.timer);
    window.removeEventListener("online", this.wake);
    window.removeEventListener("offline", this.offline);
    window.removeEventListener("focus", this.wake);
    document.removeEventListener("visibilitychange", this.visibility);
  }
}

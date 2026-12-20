import { vi } from "vitest";
import type { SessionRun } from "./lib/types";

export const makeRun = (overrides: Partial<SessionRun> = {}): SessionRun => ({
  sessionId: "s1", status: "idle", turnId: null, cursor: 0,
  liveText: "", liveThinking: "", activityLabel: null, tools: {}, toolOrder: [],
  workers: [], pendingApproval: null, browserHandoff: null, taskPlan: null, error: null,
  ...overrides,
});

export function mockRect(el: Element, rect: { left: number; top: number; width: number; height: number }) {
  return vi.spyOn(el, "getBoundingClientRect").mockReturnValue({
    ...rect, right: rect.left + rect.width, bottom: rect.top + rect.height, x: rect.left, y: rect.top, toJSON: () => ({}),
  } as DOMRect);
}

export function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

export const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), { status, headers: { "Content-Type": "application/json" } });

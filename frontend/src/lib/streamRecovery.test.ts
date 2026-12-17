import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { globalEventBus } from "./eventBus";
import { SessionStream } from "./sessionStream";

let stream: SessionStream;
beforeEach(() => {
  vi.useFakeTimers();
  stream = new SessionStream("chat", 7, {});
});
afterEach(() => {
  stream.stop();
  globalEventBus.stop();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("recovers a suspended tab without a visibility event, preserving the cursor and partial reply", async () => {
  let body!: ReadableStreamDefaultController<Uint8Array>;
  const request = vi.fn().mockResolvedValueOnce(new Response(new ReadableStream<Uint8Array>({
    start(controller) { body = controller; },
  }))).mockImplementation(() => new Promise(() => {}));
  vi.stubGlobal("fetch", request);
  const onTextDelta = vi.fn();
  stream = new SessionStream("chat", 7, { onTextDelta });
  stream.start();
  const delta = (sequence: number) => new TextEncoder().encode(
    'event: stream_item\ndata: ' + JSON.stringify({ sequence, channel: "text", state: "delta", text: "partial" }) + '\n\n',
  );
  body.enqueue(delta(8));
  await vi.advanceTimersByTimeAsync(50);
  vi.setSystemTime(Date.now() + 60_000);
  await vi.advanceTimersByTimeAsync(5000);
  expect(request.mock.calls[0][1].signal.aborted).toBe(true);
  expect(request.mock.calls[1][0]).toBe("/api/sessions/chat/live/stream?after_sequence=8&include_live=1");
  body.enqueue(delta(9));
  window.dispatchEvent(new Event("focus"));
  await vi.advanceTimersByTimeAsync(50);
  expect(request).toHaveBeenCalledTimes(2);
  expect(onTextDelta).toHaveBeenCalledTimes(1);
});

it("counts heartbeat comments, replaces a silent stream and cleans up on stop", async () => {
  let body!: ReadableStreamDefaultController<Uint8Array>;
  const request = vi.fn().mockResolvedValueOnce(new Response(new ReadableStream<Uint8Array>({
    start(controller) { body = controller; },
  }))).mockImplementation(() => new Promise(() => {}));
  vi.stubGlobal("fetch", request);
  stream.start();
  await vi.advanceTimersByTimeAsync(10_000);
  body.enqueue(new TextEncoder().encode(": heartbeat\n\n"));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(request).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(5000);
  expect(request).toHaveBeenCalledTimes(2);
  stream.stop();
  window.dispatchEvent(new Event("online"));
  await vi.advanceTimersByTimeAsync(30_000);
  expect(request).toHaveBeenCalledTimes(2);
});

it("resumes the global feed from the last event and cancels stale retries", async () => {
  const sources: Source[] = [];
  class Source extends EventTarget {
    close = vi.fn();
    onerror?: () => void;
    readonly url: string;
    constructor(url: string) { super(); this.url = url; sources.push(this); }
  }
  vi.stubGlobal("EventSource", Source);
  globalEventBus.start(3);
  sources[0].dispatchEvent(new MessageEvent("job_changed", { data: '{"seq":4}' }));
  vi.setSystemTime(Date.now() + 60_000);
  window.dispatchEvent(new Event("focus"));
  expect(sources[0].close).toHaveBeenCalled();
  expect(sources[1].url).toBe("/api/events?after=4");
  sources[1].onerror?.();
  window.dispatchEvent(new Event("online"));
  await vi.advanceTimersByTimeAsync(2000);
  expect(sources).toHaveLength(3);
  globalEventBus.stop();
  window.dispatchEvent(new Event("online"));
  expect(sources).toHaveLength(3);
});

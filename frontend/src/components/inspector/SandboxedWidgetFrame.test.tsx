import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { api } from "../../lib/api";
import { useAppStore } from "../../store/appStore";
import { SandboxedWidgetFrame, localMediaRefs } from "./SandboxedWidgetFrame";
import { FilesInspector, splitHighlightedHtmlLines } from "./FilesInspector";
import { InlineWidgetStrip } from "../chat/InlineWidgetStrip";
import { parseScheduleSpec } from "../views/SchedulesInboxView";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("SandboxedWidgetFrame & A2UI layouts", () => {
  it("lets widget HTML load https images and finds local workspace media references", () => {
    render(<SandboxedWidgetFrame block={{ id: "img", type: "html", title: "Image fixture" }} html={'<img src="https://cdn.shopify.com/x.png?v=1">'} sessionId="s1" version={1} />);
    const srcdoc = (screen.getByTitle("Image fixture") as HTMLIFrameElement).srcdoc;
    expect(srcdoc).toContain("img-src data: blob: https:");
    expect(srcdoc).toContain("connect-src 'none'");
    expect(localMediaRefs(`<img src="outputs/a.png"><img src='https://x.test/b.png'><div style="background:url(outputs/bg.jpg)"></div><img src="../etc/c.png"><img src="/api/sessions/s1/files/outputs/d.webp">`, "s1"))
      .toEqual(["outputs/a.png", "outputs/bg.jpg", "/api/sessions/s1/files/outputs/d.webp"]);
  });

  it("inlines local workspace images as data URLs", async () => {
    const response = new Response(null, { headers: { "Content-Type": "image/png" } });
    // Supply the browser Blob method locally; jsdom may not implement it.
    const blob = new Blob([], { type: "image/png" });
    Object.defineProperty(blob, "arrayBuffer", { value: vi.fn().mockResolvedValue(new Uint8Array([0, 127, 128, 255]).buffer) });
    vi.spyOn(response, "blob").mockResolvedValue(blob);
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(response);
    render(<SandboxedWidgetFrame block={{ id: "loc", type: "html", title: "Local fixture" }} html={'<img src="outputs/a.png">'} sessionId="s1" version={1} />);
    const frame = await screen.findByTitle("Local fixture") as HTMLIFrameElement;
    expect(fetchMock).toHaveBeenCalledWith("/api/sessions/s1/files/outputs/a.png", expect.anything());
    expect(frame.srcdoc).toContain("data:image/png;base64,AH+A/w==");
    expect(frame.srcdoc).not.toContain("outputs/a.png");
    expect(frame.srcdoc).not.toContain("blob:http");
  });

  it.each(["HTTP error", "unreadable blob"])("renders the widget after a local image %s", async (failure) => {
    const response = new Response(null, { status: failure === "HTTP error" ? 404 : 200 });
    const blob = new Blob([], { type: "image/png" });
    const readBytes = vi.fn().mockRejectedValue(new Error("Cannot read image"));
    Object.defineProperty(blob, "arrayBuffer", { value: readBytes });
    const readBlob = vi.spyOn(response, "blob").mockResolvedValue(blob);
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(response);

    render(<SandboxedWidgetFrame block={{ id: "loc-error", type: "html", title: "Failed local image" }} html={'<img src="outputs/a.png">'} sessionId="s1" version={1} />);
    const frame = await screen.findByTitle("Failed local image") as HTMLIFrameElement;

    expect(fetchMock).toHaveBeenCalledWith("/api/sessions/s1/files/outputs/a.png", expect.anything());
    expect(readBlob).toHaveBeenCalledTimes(failure === "HTTP error" ? 0 : 1);
    expect(readBytes).toHaveBeenCalledTimes(failure === "HTTP error" ? 0 : 1);
    expect(frame.srcdoc).toContain("outputs/a.png");
    expect(frame.srcdoc).not.toContain("data:image/png;base64,");
    expect(frame.srcdoc).not.toContain("blob:http");
  });

  it("sends resolved theme updates without replacing the widget iframe", () => {
    useAppStore.setState({ theme: "dark" });
    render(<SandboxedWidgetFrame block={{ id: "theme", type: "html", title: "Theme fixture" }} html="<p>Theme</p>" sessionId="s1" version={1} />);
    const frame = screen.getByTitle("Theme fixture") as HTMLIFrameElement;
    const postMessage = vi.fn();
    Object.defineProperty(frame, "contentWindow", { value: { postMessage }, configurable: true });
    const srcdoc = frame.srcdoc;
    document.documentElement.style.setProperty("--accent", "rebeccapurple");
    act(() => { useAppStore.setState({ theme: "light" }); });
    expect(postMessage).toHaveBeenCalledWith(expect.objectContaining({ type: "kageha:theme", theme: "light", tokens: expect.objectContaining({ accent: "rebeccapurple" }) }), "*");
    expect(frame.srcdoc).toBe(srcdoc);
    document.documentElement.style.removeProperty("--accent");
  });

  it("injects theme tokens, resizes on postMessage, and attaches structured payload on host button click", async () => {
    const post = vi.spyOn(api, "postCanvasAction").mockResolvedValue({ message: "Applied" });
    const sendMessage = vi.fn().mockResolvedValue(true);
    useAppStore.setState({ activeSessionId: "s1", theme: "dark", sendMessage });

    document.documentElement.style.setProperty("--chart-1", "rebeccapurple");
    render(
      <SandboxedWidgetFrame
        block={{
          id: "sim",
          type: "html",
          title: "Simulator",
          data: {
            html: "<div>Hi</div>",
            actions: [{ id: "apply", label: "Apply selection", style: "primary" }],
          },
        }}
        html="<div>Hi</div>"
        sessionId="s1"
        version={3}
        turnId="turn-9"
      />,
    );

    const frame = screen.getByTitle("Simulator") as HTMLIFrameElement;
    expect(frame.getAttribute("sandbox")).toBe("allow-scripts");
    expect(frame.srcdoc).toContain("connect-src 'none'");
    expect(frame.srcdoc).toContain("--chart-1:rebeccapurple");
    document.documentElement.style.removeProperty("--chart-1");

    const source = {} as MessageEventSource;
    Object.defineProperty(frame, "contentWindow", { value: source, configurable: true });

    // ResizeObserver postMessage updates iframe height within bounds
    act(() => {
      window.dispatchEvent(new MessageEvent("message", { source, data: { type: "kageha:resize", height: 512 } }));
    });
    expect(frame.style.height).toBe("512px");

    // Widget attaches structured payload and highlights declared button
    act(() => {
      window.dispatchEvent(
        new MessageEvent("message", {
          source,
          data: { type: "canvas-action", action: "apply", payload: { node: "router", window: "30d" } },
        }),
      );
    });
    const btn = screen.getByRole("button", { name: "Apply selection" });
    expect(btn.getAttribute("data-highlighted")).toBe("true");
    expect(screen.getByText(/Click .*Apply selection.* to confirm/)).toBeTruthy();
    expect(post).not.toHaveBeenCalled();

    // Toggling fullscreen keeps the exact same iframe instance mounted and shows one Close button
    fireEvent.click(screen.getByRole("button", { name: "Full screen widget" }));
    expect(screen.getByTitle("Simulator")).toBe(frame);
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Full screen widget" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(screen.getByTitle("Simulator")).toBe(frame);

    // User clicks host button -> payload + turnId submitted
    fireEvent.click(btn);
    expect(post).toHaveBeenCalledWith("s1", {
      blockId: "sim",
      actionId: "apply",
      version: 3,
      turnId: "turn-9",
      payload: { node: "router", window: "30d" },
    });
  });

  it("renders native controls block and submits structured form values", async () => {
    const post = vi.spyOn(api, "postCanvasAction").mockResolvedValue({ message: "Filtered" });
    const sendMessage = vi.fn().mockResolvedValue(true);
    useAppStore.setState({ activeSessionId: "s1", sendMessage });

    render(
      <InlineWidgetStrip
        sessionId="s1"
        turnId="turn-1"
        board={{
          version: 2,
          blocks: [
            {
              id: "filters",
              type: "controls",
              title: "Controls",
              data: {
                actionId: "update_filters",
                submitLabel: "Run filter",
                fields: [
                  { id: "period", type: "segmented", label: "Period", value: "7d", options: ["7d", "30d"] },
                  { id: "limit", type: "range", label: "Limit", value: 25, min: 10, max: 100, step: 5 },
                ],
              },
            },
          ],
        }}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "30d" }));
    fireEvent.click(screen.getByRole("button", { name: "Run filter" }));
    expect(post).toHaveBeenCalledWith("s1", {
      blockId: "filters",
      actionId: "update_filters",
      version: 2,
      turnId: "turn-1",
      payload: { period: "30d", limit: 25 },
    });
  });

  it("applies agent ui_command directives to open files at line numbers and switch panel layout", () => {
    useAppStore.getState().applyUiCommand({
      action: "open",
      surface: "files",
      path: "src/main.rs",
      line: 42,
      panel_size: "wide",
    });
    const state = useAppStore.getState();
    expect(state.inspectorOpen).toBe(true);
    expect(state.inspectorTab).toBe("files");
    expect(state.selectedFilePath).toBe("src/main.rs");
    expect(state.selectedFileLine).toBe(42);
    expect(state.inspectorMode).toBe("wide");

    // Closing a specific surface closes only that tab, and panel_size="default" restores default width
    useAppStore.getState().applyUiCommand({ action: "layout", panel_size: "compact" });
    expect(useAppStore.getState().inspectorWidth).toBe(380);
    useAppStore.getState().applyUiCommand({ action: "layout", panel_size: "default" });
    expect(useAppStore.getState().inspectorWidth).toBe(440);
    useAppStore.getState().applyUiCommand({ action: "close", surface: "files" });
    expect(useAppStore.getState().stageTabs).not.toContain("files");
  });

  it("balances multi-line highlighted span tags and parses cron day-of-week specs", () => {
    const balanced = splitHighlightedHtmlLines('<span class="hljs-comment">/* line1\nline2 */</span>');
    expect(balanced).toEqual([
      '<span class="hljs-comment">/* line1</span>',
      '<span class="hljs-comment">line2 */</span>',
    ]);

    const weekly = parseScheduleSpec("30 9 * * 1", "daily", "09:00");
    expect(weekly.cadence).toBe("weekly");
    expect(weekly.time).toBe("09:30");
    expect(weekly.derivedStartDate).toMatch(/^\d{4}-\d{2}-\d{2}$/);

    const monthly = parseScheduleSpec("0 8 15 * *", "daily", "09:00");
    expect(monthly.cadence).toBe("monthly");
    expect(monthly.time).toBe("08:00");
    expect(monthly.derivedStartDate).toMatch(/^\d{4}-\d{2}-15$/);
  });

  it("resolves workspace-prefixed artifacts and relative Markdown images in FilesInspector", async () => {
    vi.spyOn(api, "listSessionFiles").mockResolvedValue({
      files: [{ path: "workspace/outputs/report.md", name: "report.md", mime: "text/markdown" }],
    });
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response("![Chart](chart.png)", { headers: { "Content-Type": "text/markdown" } }),
    );
    useAppStore.setState({ activeSessionId: "s1", selectedFilePath: "outputs/report.md", selectedFileLine: null, artifactVersion: 1 });
    render(<FilesInspector />);
    const img = await screen.findByRole("img", { name: "Chart" }) as HTMLImageElement;
    expect(fetchMock).toHaveBeenCalledWith("/api/sessions/s1/files/workspace/outputs/report.md", expect.anything());
    expect(img.getAttribute("src")).toBe("/api/sessions/s1/files/workspace/outputs/chart.png");
  });

  it("enforces strict CSP on bound widgets, surfaces script errors, flushes saveState on unmount, routes LivingDesk state, and blocks readOnly writes", async () => {
    const attachBridge = (frame: HTMLIFrameElement) => {
      const postMessage = vi.fn();
      const source = { postMessage } as unknown as MessageEventSource;
      Object.defineProperty(frame, "contentWindow", { value: source, configurable: true });
      return { postMessage, emit: (data: unknown) => act(() => { window.dispatchEvent(new MessageEvent("message", { source, data })); }) };
    };
    const saveState = vi.spyOn(api, "saveCanvasState").mockResolvedValue({ ok: true, blockId: "calc" });
    const saveSurface = vi.spyOn(api, "saveSurfaceState").mockResolvedValue({ ok: true, blockId: "calc" });
    const getBindings = vi.spyOn(api, "getCanvasBindings").mockResolvedValue({ ok: true, data: { metrics: { revenue: 42000 } } });
    const sendMessage = vi.fn().mockResolvedValue(true);
    useAppStore.setState({ activeSessionId: "s1", theme: "dark", sendMessage });

    const { unmount } = render(
      <SandboxedWidgetFrame
        block={{ id: "calc", type: "html", title: "Revenue Calc", data: { html: "<p>Calc</p>", bindings: [{ key: "metrics", kind: "file", path: "outputs/metrics.json" }] } }}
        html="<p>Calc</p>" sessionId="s1" version={1}
      />,
    );
    const frame = screen.getByTitle("Revenue Calc") as HTMLIFrameElement;
    expect(frame.srcdoc).toContain("kageha:save-state");
    expect(frame.srcdoc).toContain("kageha:data");
    expect(frame.srcdoc).not.toContain("img-src data: blob: https:");
    const bridge = attachBridge(frame);

    fireEvent.load(frame);
    await waitFor(() => expect(getBindings).toHaveBeenCalledWith("s1", "calc", undefined, expect.any(AbortSignal)));
    await waitFor(() => expect(bridge.postMessage).toHaveBeenCalledWith({ type: "kageha:data", data: { metrics: { revenue: 42000 } } }, "*"));

    bridge.emit({ type: "kageha:error", message: "ReferenceError: foo is not defined", line: 12, col: 4 });
    expect(screen.getByRole("alert").textContent).toContain("ReferenceError: foo is not defined");
    fireEvent.click(await screen.findByRole("button", { name: /Fix with Kageha/i }));
    await waitFor(() => expect(sendMessage).toHaveBeenCalledWith(expect.stringContaining('canvas(action:"inspect")'), { sessionId: "s1" }));
    await screen.findByRole("button", { name: /Repair requested/i });

    bridge.emit({ type: "kageha:save-state", state: { rate: 5.5 } });
    unmount();
    expect(saveState).toHaveBeenCalledWith("s1", { blockId: "calc", state: { rate: 5.5 }, expectedVersion: 1 });

    const surfaceView = render(
      <SandboxedWidgetFrame block={{ id: "calc", type: "html", title: "Pinned Calc", data: { html: "<p>P</p>" } }} html="<p>P</p>" sessionId="s1" surfaceId="app-123" version={2} />,
    );
    attachBridge(screen.getByTitle("Pinned Calc") as HTMLIFrameElement).emit({ type: "kageha:save-state", state: { tab: "annual" } });
    surfaceView.unmount();
    expect(saveSurface).toHaveBeenCalledWith("app-123", { blockId: "calc", state: { tab: "annual" }, expectedVersion: 2 });

    saveState.mockClear(); getBindings.mockClear();
    const roView = render(
      <SandboxedWidgetFrame block={{ id: "calc", type: "html", title: "Old Rev", data: { html: "<p>Old</p>", bindings: [{ key: "m", kind: "file", path: "a.json" }] } }} html="<p>Old</p>" sessionId="s1" version={1} readOnly />,
    );
    const roFrame = screen.getByTitle("Old Rev") as HTMLIFrameElement;
    const roBridge = attachBridge(roFrame);
    fireEvent.load(roFrame);
    roBridge.emit({ type: "kageha:save-state", state: { hacked: true } });
    roView.unmount();
    expect(saveState).not.toHaveBeenCalled();
    expect(getBindings).not.toHaveBeenCalled();
  });
});

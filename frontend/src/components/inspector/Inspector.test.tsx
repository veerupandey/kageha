import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { api } from "../../lib/api";
import type { SessionRun } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { CanvasInspector } from "./CanvasInspector";
import { FilesInspector } from "./FilesInspector";
import { LiveInspector } from "./LiveInspector";
import { RightInspector } from "./RightInspector";
import { SubagentsInspector } from "./SubagentsInspector";
import { PreviewInspector } from "./PreviewInspector";
import { AppShell } from "../shell/AppShell";
import { makeRun } from "../../testHelpers";

vi.mock("../chat/ThreadView", () => ({ ThreadView: () => <div>Chat</div> }));

class FakeSocket {
  static OPEN = 1;
  static instances: FakeSocket[] = [];
  readyState = 1; binaryType = "blob";
  onopen: (() => void) | null = null; onclose: (() => void) | null = null; onerror: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  send = vi.fn(); close = vi.fn();
  readonly url: string | URL;
  constructor(url: string | URL) { this.url = url; FakeSocket.instances.push(this); }
  emit(data: unknown) { this.onmessage?.({ data }); }
}

const original = useAppStore.getState();
const run = (workers: SessionRun["workers"]): SessionRun => makeRun({ status: "streaming", turnId: "t1", workers });

beforeEach(() => {
  FakeSocket.instances = [];
  vi.stubGlobal("WebSocket", FakeSocket);
  useAppStore.setState({
    ...original, activeSessionId: "s1", artifactVersion: 0, liveVersion: 0, liveMode: "browser",
    stageTabs: ["files", "subagents"], agentActiveSurface: null, inspectorTab: "files", inspectorOpen: true,
  });
  vi.spyOn(api, "listSessionFiles").mockResolvedValue({ files: [{ path: "src/main.rs", name: "main.rs", mime: "text/plain" }] });
  vi.spyOn(api, "getSessionCanvas").mockResolvedValue({ canvas_cards: [] });
  vi.spyOn(api, "getCanvasHistory").mockResolvedValue({ activeBranch: "main", headVersion: 0, branches: [], revisions: [] });
  vi.spyOn(api, "json").mockResolvedValue({ bindingId: "b1", url: "https://example.org", tabs: [] });
  vi.spyOn(api, "getComputerState").mockResolvedValue({ provider: "local_mac", available: true, connected: false, lockedBy: null });
  vi.spyOn(api, "getComputerPreview").mockResolvedValue({ status: "error", error: { message: "No selected window" } });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  useAppStore.setState(original);
});

describe("unified inspector", () => {
  it("switches tabs with arrow keys and closes through the store", async () => {
    render(<RightInspector />);
    const files = screen.getByRole("tab", { name: "Files" });
    fireEvent.keyDown(files, { key: "ArrowRight" });
    expect(useAppStore.getState().inspectorTab).toBe("subagents");
    expect(screen.getByRole("tab", { name: "Subagents" }).getAttribute("aria-selected")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Close Agent panel" }));
    expect(useAppStore.getState().inspectorOpen).toBe(false);
    await act(async () => {});
  });

  it("keeps both inspector controls outside the scrollable strip with five open tabs", async () => {
    useAppStore.setState({ stageTabs: ["browser", "computer", "docker", "files", "canvas"] });
    render(<RightInspector />);
    const strip = screen.getByRole("tablist").closest(".overflow-x-auto");
    const add = screen.getByRole("button", { name: "Agent panel options" });
    const close = screen.getByRole("button", { name: "Close Agent panel" });
    expect(strip).not.toBeNull();
    expect(within(strip as HTMLElement).getAllByRole("tab")).toHaveLength(5);
    expect(strip?.contains(add)).toBe(false);
    expect(strip?.contains(close)).toBe(false);
    expect(add.parentElement).toBe(close.parentElement);
    expect(add.parentElement?.classList.contains("shrink-0")).toBe(true);
    await screen.findByText("1 file");
  });

  it("keeps an open Canvas mounted while hidden and releases it when closed", async () => {
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: { version: 1, blocks: [{ id: "widget", type: "html", title: "Widget", html: "<p>Ready</p>" }] } });
    useAppStore.setState({ inspectorTab: "canvas", stageTabs: ["canvas", "files"] });
    render(<RightInspector />);
    const frame = await screen.findByTitle("Widget");
    fireEvent.click(screen.getByRole("tab", { name: "Files" }));
    expect(screen.getByTitle("Widget")).toBe(frame);
    fireEvent.click(screen.getByRole("button", { name: "Close Canvas tab" }));
    expect(screen.queryByTitle("Widget")).toBeNull();
    act(() => useAppStore.getState().openStageTab("canvas"));
    expect(await screen.findByTitle("Widget")).not.toBe(frame);
    expect(api.getSessionCanvas).toHaveBeenCalledTimes(2);
  });

  it("enters fullscreen from overflow and exits from the tab strip", async () => {
    render(<RightInspector />);
    expect(screen.queryByRole("button", { name: /Expand panel wide/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Agent panel options" }));
    expect(await screen.findByRole("button", { name: "Computer (Linux)" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Full screen" }));
    expect(useAppStore.getState().inspectorMode).toBe("fullscreen");
    expect(screen.getByRole("banner").contains(screen.getByRole("button", { name: "Exit full screen" }))).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Exit full screen" }));
    expect(useAppStore.getState().inspectorMode).toBe("default");
    await screen.findByText("1 file");
  });

  it.each(["README.md", "diagram.mmd"])("opens %s at the requested source line and jumps from the badge", async (path) => {
    vi.mocked(api.listSessionFiles).mockResolvedValue({ files: [] });
    vi.stubGlobal("fetch", vi.fn(async () => new Response("# Readme\n\nMore content")));
    const scroll = vi.fn();
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scroll });
    useAppStore.setState({ selectedFilePath: path, selectedFileLine: 2 });
    const { container } = render(<RightInspector />);
    const target = await waitFor(() => {
      const line = container.querySelector('[data-highlighted-line="true"]');
      expect(line?.getAttribute("data-line")).toBe("2");
      return line;
    });
    expect(scroll.mock.contexts.at(-1)).toBe(target);
    expect(screen.getAllByText(path)).toHaveLength(1);
    expect(screen.queryByRole("button", { name: "Close file" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "View rendered" }));
    fireEvent.click(screen.getByRole("button", { name: "Show line 2" }));
    expect(scroll.mock.contexts.at(-1)).toBe(container.querySelector('[data-line="2"]'));
    act(() => useAppStore.setState({ selectedFileLine: 3 }));
    expect(container.querySelector('[data-highlighted-line="true"]')?.getAttribute("data-line")).toBe("3");
    delete (HTMLElement.prototype as Partial<HTMLElement>).scrollIntoView;
  });

  it("waits for artifact scope and never probes workspace files through the session route", async () => {
    let resolveList: (value: { files: { path: string; name: string }[] }) => void = () => {};
    vi.mocked(api.listSessionFiles).mockImplementationOnce(() => new Promise((resolve) => { resolveList = resolve; }));
    const fetchFile = vi.fn(async () => new Response("Contents"));
    vi.stubGlobal("fetch", fetchFile);
    useAppStore.setState({ selectedFilePath: "README.md" });
    render(<FilesInspector />);
    expect(fetchFile).not.toHaveBeenCalled();
    await act(async () => resolveList({ files: [{ path: "src/main.rs", name: "main.rs" }] }));
    await waitFor(() => expect(fetchFile).toHaveBeenCalledWith("/api/project/file?path=README.md", expect.anything()));
    act(() => useAppStore.setState({ selectedFilePath: "src/main.rs" }));
    await waitFor(() => expect(fetchFile).toHaveBeenLastCalledWith("/api/sessions/s1/files/src/main.rs", expect.anything()));
    expect(fetchFile).toHaveBeenCalledWith("/api/sessions/s1/workspace/lineage?path=src%2Fmain.rs", expect.anything());
    expect(fetchFile).toHaveBeenCalledTimes(3);
  });

  it("uses the parent directory for nested HTML and hides app preview for root HTML", async () => {
    const openPreview = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("fetch", vi.fn(async () => new Response("<p>App</p>")));
    useAppStore.setState({ selectedFilePath: "index.html", openPreviewInInspector: openPreview });
    render(<FilesInspector />);
    await waitFor(() => expect(screen.getAllByTitle("index.html").some((el) => el.tagName === "IFRAME")).toBe(true));
    expect(screen.queryByRole("button", { name: "Open in App Preview" })).toBeNull();
    act(() => useAppStore.setState({ selectedFilePath: "output/app/index.html" }));
    fireEvent.click(await screen.findByRole("button", { name: "Open in App Preview" }));
    expect(openPreview).toHaveBeenCalledWith("s1", { dir_path: "output/app" });
  });

  it("targets primary and extra stage blocks on repeated focus commands", async () => {
    const scroll = vi.fn();
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scroll });
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: {
      version: 3, title: "Board", layout: { mode: "stage" }, blocks: [
        { id: "primary", type: "markdown", emphasis: "hero", data: { text: "Primary" } },
        { id: "extra", type: "markdown", data: { text: "Extra" } },
      ],
    } });
    useAppStore.setState({ selectedCanvasCardId: "primary", changedCanvasCardIds: ["extra"] });
    render(<CanvasInspector />);
    const primary = (await screen.findByText("Primary")).closest("[data-block-id]");
    const extra = screen.getByText("Extra").closest("[data-block-id]");
    expect(primary?.getAttribute("data-block-id")).toBe("primary");
    expect(extra?.getAttribute("data-changed")).toBe("true");
    await waitFor(() => expect(scroll.mock.contexts.at(-1)).toBe(primary));
    act(() => useAppStore.setState({ selectedCanvasCardId: "extra", canvasFocusNonce: 1 }));
    expect(scroll.mock.contexts.at(-1)).toBe(extra);
    expect(extra?.className).toContain("ring-2");
    act(() => useAppStore.setState({ canvasFocusNonce: 2 }));
    expect(scroll).toHaveBeenCalledTimes(3);
    delete (HTMLElement.prototype as Partial<HTMLElement>).scrollIntoView;
    expect(screen.queryByRole("heading", { name: "Board" })).toBeNull();
  });

  it("toggles visual pointing selection when clicking a Canvas card", async () => {
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: {
      version: 2, layout: { mode: "bento" }, blocks: [
        { id: "kpi_rev", type: "markdown", title: "Revenue", data: { text: "$120k" } },
      ],
    } });
    useAppStore.setState({ selectedCanvasCardId: null });
    render(<CanvasInspector />);
    const card = (await screen.findByText("$120k")).closest("[data-block-id]") as HTMLElement;
    fireEvent.click(card);
    expect(useAppStore.getState().selectedCanvasCardId).toBe("kpi_rev");
    expect(screen.getByText("Selected")).toBeTruthy();
    fireEvent.click(card);
    expect(useAppStore.getState().selectedCanvasCardId).toBeNull();
  });

  it("scrubs Canvas history, compares competing branches side-by-side, promotes a winner, and pins as Personal App", async () => {
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: {
      version: 3, title: "Q4 Plan", layout: { mode: "bento" }, blocks: [
        { id: "main_b", type: "markdown", title: "Main Draft", data: { text: "Main v3 content" } },
      ],
    } });
    vi.mocked(api.getCanvasHistory).mockResolvedValue({
      activeBranch: "main",
      headVersion: 3,
      branches: [
        { id: "main", headRevision: 3, count: 2, blockCount: 1, updatedAt: 300, active: true },
        { id: "option-b", headRevision: 2, count: 1, blockCount: 1, updatedAt: 200, active: false },
      ],
      revisions: [
        { revision: 1, branchId: "main", op: "set", blockCount: 1, createdAt: 100 },
        { revision: 2, branchId: "option-b", op: "set", blockCount: 1, createdAt: 200 },
        { revision: 3, branchId: "main", op: "upsert", blockCount: 1, createdAt: 300 },
      ],
    });
    vi.spyOn(api, "getCanvasRevision").mockImplementation(async (_sid, rev) => ({
      revision: rev,
      branchId: rev === 2 ? "option-b" : "main",
      createdAt: rev * 100,
      board: {
        version: rev,
        blocks: [{ id: `b${rev}`, type: "markdown", data: { text: rev === 1 ? "Historical v1" : rev === 2 ? "Minimal Option B" : "Main v3 content" } }],
      },
    }));
    const restoreSpy = vi.spyOn(api, "restoreCanvas").mockResolvedValue({ ok: true, version: 4, branch: "main", board: { version: 4, blocks: [] } });
    const pinSpy = vi.spyOn(api, "pinCanvasAsApp").mockResolvedValue({
      ok: true,
      surface: { id: "app-1", workspaceId: "default", origin: { sessionId: "s1" }, revision: 1, branchId: "main", state: "pinned_app", title: "Q4 Plan", board: { version: 3, blocks: [] }, actions: [], evidence: [], updatedAt: 400 },
    });
    vi.spyOn(api, "getWorkInbox").mockResolvedValue({ attention: [], results: [], surfaces: [] });

    render(<CanvasInspector />);
    await screen.findByText("Main v3 content");

    // Time-travel scrub to v1
    fireEvent.click(screen.getByRole("button", { name: /History \(3\)/ }));
    fireEvent.change(screen.getByRole("slider", { name: "Scrub canvas revisions" }), { target: { value: "0" } });
    await screen.findByText("Historical v1");
    fireEvent.click(screen.getByRole("button", { name: "Latest" }));
    await screen.findByText("Main v3 content");

    // Side-by-side Branch Compare auto-widens panel + Promote winner restores default mode
    expect(useAppStore.getState().inspectorMode).toBe("default");
    fireEvent.click(screen.getByRole("button", { name: /Compare \(2\)/ }));
    expect(useAppStore.getState().inspectorMode).toBe("wide");
    await screen.findByText("Minimal Option B");
    const promoteButtons = screen.getAllByRole("button", { name: "Promote winner" });
    fireEvent.click(promoteButtons[1]);
    await waitFor(() => expect(restoreSpy).toHaveBeenCalledWith("s1", { branch: "option-b", promote: true }));
    expect(useAppStore.getState().inspectorMode).toBe("default");

    // Keep as Personal App
    fireEvent.click(screen.getByRole("button", { name: "Keep as App" }));
    await waitFor(() => expect(pinSpy).toHaveBeenCalledWith({ session_id: "s1", title: "Q4 Plan" }));
    await screen.findByText("Saved to Desk");
  });

  it("keeps preview content and primary actions visible with secondary controls in overflow", async () => {
    const stop = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ closeSessionPreview: stop, previewBySession: { s1: { token: "p1", mode: "proxy", url: "http://localhost:4321", port: 4321, job_id: "j1", title: "App" } } });
    render(<PreviewInspector />);
    const frame = screen.getByTitle("App");
    expect(screen.getByRole("button", { name: "Reload preview" })).toBeTruthy();
    expect(screen.getByRole("link", { name: "Open preview in new tab" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Mobile (390px)" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Preview options" }));
    fireEvent.click(await screen.findByRole("button", { name: "Mobile (390px)" }));
    expect(frame.getAttribute("style")).toContain("390px");
    fireEvent.click(screen.getByRole("button", { name: "Stop preview server" }));
    await waitFor(() => expect(stop).toHaveBeenCalledWith("s1", true));
  });

  it("collapses the sidebar below 1200px, respects manual reopen, and preserves keyboard resizing", async () => {
    const viewport = vi.spyOn(window, "innerWidth", "get").mockReturnValue(1100);
    useAppStore.setState({ booted: true, bootError: null, boot: vi.fn().mockResolvedValue(undefined), sidebarOpen: true, inspectorOpen: true });
    render(<AppShell />);
    expect(useAppStore.getState().sidebarOpen).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Expand sidebar" }));
    viewport.mockReturnValue(1050);
    fireEvent(window, new Event("resize"));
    expect(useAppStore.getState().sidebarOpen).toBe(true);
    for (const separator of screen.getAllByRole("separator")) expect(separator.firstElementChild?.className).toContain("bg-[var(--border)]");
    const sidebarWidth = useAppStore.getState().sidebarWidth;
    fireEvent.keyDown(screen.getByRole("separator", { name: "Resize sidebar" }), { key: "ArrowRight" });
    expect(useAppStore.getState().sidebarWidth).toBe(sidebarWidth + 16);
    const panelWidth = useAppStore.getState().inspectorWidth;
    vi.spyOn(screen.getByRole("separator", { name: "Resize Agent panel" }).nextElementSibling!, "getBoundingClientRect").mockReturnValue({ width: panelWidth } as DOMRect);
    fireEvent.keyDown(screen.getByRole("separator", { name: "Resize Agent panel" }), { key: "ArrowLeft" });
    expect(useAppStore.getState().inspectorWidth).toBe(panelWidth + 24);
    expect(screen.getByRole("main").className).toContain("min-w-[480px]");
    viewport.mockReturnValue(1440);
    fireEvent(window, new Event("resize"));
    act(() => useAppStore.getState().applyUiCommand({ action: "layout", panel_size: "wide" }));
    expect(useAppStore.getState().inspectorMode).toBe("wide");
    expect(parseFloat((screen.getByRole("separator", { name: "Resize Agent panel" }).nextElementSibling as HTMLElement).style.width)).toBeGreaterThan(panelWidth);
    act(() => useAppStore.getState().setInspectorMode("fullscreen"));
    fireEvent.keyDown(window, { key: "Escape" });
    expect(useAppStore.getState().inspectorMode).toBe("default");
    await screen.findByText("1 file");
  });

  it("scales right panel width responsively with screen size until manually resized and resets on double-click", async () => {
    const viewport = vi.spyOn(window, "innerWidth", "get").mockReturnValue(1920);
    useAppStore.setState({
      booted: true, bootError: null, boot: vi.fn().mockResolvedValue(undefined),
      sidebarOpen: true, sidebarWidth: 260, inspectorOpen: true, inspectorTab: "live", liveMode: "browser",
      inspectorWidth: 440, inspectorWidthManual: false, inspectorMode: "default",
    });
    render(<AppShell />);
    const sep = screen.getByRole("separator", { name: "Resize Agent panel" });
    const panel = sep.nextElementSibling as HTMLElement;
    expect(parseFloat(panel.style.width)).toBe(Math.round(1920 * 0.48));

    viewport.mockReturnValue(2560);
    fireEvent(window, new Event("resize"));
    expect(parseFloat(panel.style.width)).toBe(1200);

    viewport.mockReturnValue(1440);
    fireEvent(window, new Event("resize"));
    expect(parseFloat(panel.style.width)).toBe(684);

    // Manual keyboard resize pins width until double-click restores screen-proportional scaling.
    vi.spyOn(panel, "getBoundingClientRect").mockReturnValue({ width: 684 } as DOMRect);
    fireEvent.keyDown(sep, { key: "ArrowRight" });
    expect(useAppStore.getState().inspectorWidthManual).toBe(true);
    expect(parseFloat(panel.style.width)).toBe(660);

    viewport.mockReturnValue(2560);
    fireEvent(window, new Event("resize"));
    expect(parseFloat(panel.style.width)).toBe(660);

    fireEvent.doubleClick(sep);
    expect(useAppStore.getState().inspectorWidthManual).toBe(false);
    expect(parseFloat(panel.style.width)).toBe(1200);
  });

  it("counts one file using the singular label", async () => {
    vi.mocked(api.listSessionFiles).mockResolvedValue({ files: [
      { path: "src", name: "src", is_dir: true },
      { path: "src/main.rs", name: "main.rs" },
    ] });
    render(<FilesInspector />);
    await waitFor(() => expect(screen.getByRole("status").textContent).toBe("1 file"));
  });

  it("refreshes artifacts on version changes and ignores obsolete requests", async () => {
    let resolveOld: ((value: { files: { path: string; name: string }[] }) => void) | undefined;
    vi.mocked(api.listSessionFiles).mockImplementationOnce(() => new Promise((resolve) => { resolveOld = resolve; }));
    render(<FilesInspector />);
    act(() => useAppStore.setState({ artifactVersion: 1 }));
    await screen.findByRole("button", { name: "main.rs" });
    await act(async () => { resolveOld?.({ files: [{ path: "obsolete.txt", name: "obsolete.txt" }] }); });
    expect(screen.queryByText("obsolete.txt")).toBeNull();
    expect(api.listSessionFiles).toHaveBeenCalledTimes(2);
    act(() => useAppStore.setState({ activeSessionId: "s2" }));
    await waitFor(() => expect(api.listSessionFiles).toHaveBeenLastCalledWith("s2"));
  });

  it("auto-renders sandboxed HTML with theme tokens and only submits declared host button clicks", async () => {
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: {
      version: 7,
      blocks: [{ id: "demo", type: "html", title: "Demo", data: { html: "<script>kagehaCanvas.action('run')</script>", actions: [{ id: "run", label: "Run report" }] } }],
    } });
    const post = vi.spyOn(api, "postCanvasAction").mockResolvedValue({ message: "User clicked Run report" });
    const sendMessage = vi.fn().mockResolvedValue(true);
    useAppStore.setState({ sendMessage });
    render(<CanvasInspector />);
    const frame = (await screen.findByTitle("Demo")) as HTMLIFrameElement;
    const action = screen.getByRole("button", { name: "Run report" });
    expect(post).not.toHaveBeenCalled();
    expect(frame.getAttribute("sandbox")).toBe("allow-scripts");
    expect(frame.srcdoc).toContain("frame-src 'none'");
    expect(frame.srcdoc).toContain("--accent");

    function postFrom(source: MessageEventSource | null, id: string, type = "canvas-action") {
      act(() => window.dispatchEvent(new MessageEvent("message", { source, data: { type, action: id } })));
    }
    postFrom(window, "run");
    postFrom(frame.contentWindow, "unknown");
    expect(action.hasAttribute("data-highlighted")).toBe(false);
    postFrom(frame.contentWindow, "run", "kageha:canvas-action");
    expect(action.getAttribute("data-highlighted")).toBe("true");
    expect(post).not.toHaveBeenCalled();

    fireEvent.click(action);
    expect(post).toHaveBeenCalledOnce();
    expect(post).toHaveBeenCalledWith("s1", { blockId: "demo", actionId: "run", version: 7 });
    await waitFor(() => expect(sendMessage).toHaveBeenCalledWith("User clicked Run report", { sessionId: "s1" }));
    fireEvent.click(screen.getByRole("button", { name: "Pause interactive preview" }));
    expect(screen.queryByTitle("Demo")).toBeNull();
  });

  it("renders typed board content, five SVG chart types, and a standalone action", async () => {
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: {
      version: 2, title: "Results", layout: { mode: "bento" },
      blocks: [
        { id: "note", type: "markdown", data: { text: "Saved result" } },
        { id: "metric", type: "kpi", data: { label: "Revenue", value: 42, trend: "up", delta: "+2" } },
        { id: "list", type: "list", data: { items: [{ title: "Listed result" }] } },
        { id: "table", type: "table", data: { columns: [{ key: "a", label: "Column A" }], rows: [{ a: "First cell" }, { a: "Hidden cell" }], maxRows: 1 } },
        ...["line", "bar", "area", "pie", "scatter"].map((kind) => ({
          id: kind, type: "chart", data: { kind, series: [{ name: "Series", points: [[1, 2], [2, 4]] }] },
        })),
        { id: "image", type: "image", data: { src: "https://example.org/example.png", alt: "Observation" } },
        { id: "code", type: "code", data: { language: "rust", text: "fn demo() {}" } },
        { id: "callout", type: "callout", data: { text: "Remember this" } },
        { id: "steps", type: "steps", data: { steps: [{ label: "Check source", status: "done" }] } },
        { id: "timeline", type: "timeline", data: { events: [{ time: "Noon", label: "Scheduled" }] } },
        { id: "kv", type: "kv", data: { pairs: [{ k: "Owner", v: "Kageha" }] } },
        { id: "link", type: "link-card", data: { url: "https://example.org", title: "Read source" } },
        { id: "actions", type: "actions", data: { buttons: [{ id: "refresh", label: "Refresh report" }] } },
      ],
    } });
    const post = vi.spyOn(api, "postCanvasAction").mockResolvedValue({ ok: true });
    useAppStore.setState({ selectedCanvasCardId: "table", changedCanvasCardIds: ["table"] });
    render(<CanvasInspector />);
    await screen.findByText("Saved result");
    expect(screen.queryByRole("heading", { name: "Results" })).toBeNull();
    for (const content of ["Saved result", "Revenue", "Listed result", "First cell", "Remember this", "Check source", "Scheduled", "Owner"]) {
      expect(screen.getByText(content)).toBeTruthy();
    }
    expect(screen.getByText((_, el) => el?.tagName === "CODE" && el.textContent === "fn demo() {}")).toBeTruthy();
    expect(screen.queryByText("Hidden cell")).toBeNull();
    expect(screen.getByRole("table").closest("article")?.getAttribute("data-changed")).toBe("true");
    for (const kind of ["line", "bar", "area", "pie", "scatter"]) {
      expect(screen.getByRole("img", { name: `${kind} chart` }).tagName.toLowerCase()).toBe("svg");
    }
    expect(screen.getByRole("link", { name: "Read source" })).toBeTruthy();
    expect(screen.getByRole("img", { name: "Observation" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Refresh report" }));
    await waitFor(() => expect(post).toHaveBeenCalledWith("s1", { blockId: "actions", actionId: "refresh", version: 2 }));
  });

  it("renders spatial freeform boards with clamped coordinates, touch drag/resize handles, and layout persistence", async () => {
    const blocks = [
      { id: "old", type: "markdown", placement: { x: -500, y: 900, w: 200, h: 80, z: 9 }, data: { text: "Old spatial note" } },
      { id: "new", type: "markdown", data: { text: "Unpositioned note" } },
      { id: "flow", type: "svg", title: "Flow", placement: { x: 40, y: 60, w: 320, z: 2 }, data: { svg: "<svg viewBox='0 0 100 40'><rect width='100' height='40'/></svg>", alt: "Flow diagram" } },
    ];
    const updateLayout = vi.spyOn(api, "updateCanvasLayout").mockResolvedValue({
      ok: true, version: 2, branch: "main", changed: ["flow"],
      board: {
        version: 2, layout: { mode: "freeform", width: 1600, height: 1000 },
        blocks: [
          { ...blocks[0], placement: { x: 0, y: 900, w: 200, h: 120, z: 9 } },
          blocks[1],
          { ...blocks[2], placement: { x: 140, y: 120, w: 320, h: 320, z: 10 } },
        ],
      },
    });
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ branch: "main", canvas_cards: { version: 1, layout: { mode: "freeform", width: 1600, height: 1000 }, blocks } });
    render(<CanvasInspector />);
    const note = await screen.findByText("Old spatial note");
    const article = note.closest("article");
    expect(article?.parentElement?.getAttribute("data-canvas-mode")).toBe("freeform");
    // Negative legacy x is clamped to 0 so it can never be stranded off-board.
    expect(article?.style.position).toBe("absolute");
    expect(article?.style.left).toBe("0px");
    expect(screen.getByText("Unpositioned note")).toBeTruthy();
    const diagram = screen.getByLabelText("Flow diagram");
    expect(diagram.querySelector("svg rect")).toBeTruthy();

    // Drag the Flow card via its touch-action:none grip handle; pointerup carries extra flick delta.
    const grip = screen.getByRole("button", { name: "Move Flow" });
    expect(grip.style.touchAction).toBe("none");
    fireEvent.pointerDown(grip, { pointerId: 1, isPrimary: true, pointerType: "touch", clientX: 50, clientY: 70 });
    expect(document.querySelector("[data-canvas-drag-shield]")).toBeTruthy();
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 110, clientY: 100 });
    fireEvent.pointerUp(window, { pointerId: 1, clientX: 150, clientY: 130 });
    expect(document.querySelector("[data-canvas-drag-shield]")).toBeNull();
    await waitFor(() => expect(updateLayout).toHaveBeenCalledWith("s1", {
      branch: "main",
      expectedVersion: 1,
      changes: [{ id: "flow", placement: { x: 140, y: 120, w: 320, h: 320, z: 10 } }],
    }));

    // Window blur mid-drag cancels cleanly without persisting or leaving a stuck shield.
    const resizeGrip = screen.getByRole("button", { name: "Resize Flow" });
    fireEvent.pointerDown(resizeGrip, { pointerId: 2, isPrimary: true, pointerType: "mouse", button: 0, clientX: 200, clientY: 200 });
    expect(document.querySelector("[data-canvas-drag-shield]")).toBeTruthy();
    fireEvent.pointerMove(window, { pointerId: 2, clientX: 260, clientY: 260 });
    fireEvent(window, new Event("blur"));
    expect(document.querySelector("[data-canvas-drag-shield]")).toBeNull();
    expect(updateLayout).toHaveBeenCalledTimes(1);
  });

  it("supports Canvas Draw-Back sketching, undo, hit-testing, and PNG attachment to composer", async () => {
    const mockCtx = {
      clearRect: vi.fn(), fillRect: vi.fn(), strokeRect: vi.fn(), fillText: vi.fn(),
      beginPath: vi.fn(), arc: vi.fn(), fill: vi.fn(), moveTo: vi.fn(), lineTo: vi.fn(),
      quadraticCurveTo: vi.fn(), stroke: vi.fn(),
    } as unknown as CanvasRenderingContext2D;
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(mockCtx);
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((cb) => cb(new Blob(["png"], { type: "image/png" })));
    const upload = vi.spyOn(api, "uploadFile").mockResolvedValue({ path: "inputs/canvas-sketch-v3.png", name: "canvas-sketch-v3.png", size: 512 });
    vi.mocked(api.getSessionCanvas).mockResolvedValue({
      branch: "main", canvas_cards: { version: 3, blocks: [{ id: "metrics", type: "markdown", title: "Metrics", data: { text: "KPI block" } }] },
    });
    render(<CanvasInspector />);
    expect(await screen.findByText("KPI block")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Sketch over Canvas" }));
    const pad = screen.getByLabelText("Canvas sketch pad");
    expect(pad.style.touchAction).toBe("none");

    fireEvent.pointerDown(pad, { pointerId: 1, isPrimary: true, pointerType: "pen", pressure: 0.7, clientX: 20, clientY: 20 });
    fireEvent.pointerMove(pad, { pointerId: 1, clientX: 60, clientY: 60 });
    fireEvent.pointerUp(pad, { pointerId: 1, clientX: 60, clientY: 60 });
    fireEvent.pointerDown(pad, { pointerId: 2, isPrimary: true, pointerType: "mouse", button: 0, clientX: 90, clientY: 90 });
    fireEvent.pointerUp(pad, { pointerId: 2, clientX: 95, clientY: 95 });
    fireEvent.click(screen.getByRole("button", { name: "Undo stroke" }));

    fireEvent.click(screen.getByRole("button", { name: "Attach" }));
    await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
    expect(upload.mock.calls[0][0]).toBe("s1");
    expect(upload.mock.calls[0][1]).toBeInstanceOf(File);
    expect((upload.mock.calls[0][1] as File).name).toBe("canvas-sketch-v3.png");
    const draft = useAppStore.getState().composerDrafts.s1;
    expect(draft?.text).toContain("[Canvas sketch · v3");
    expect(draft?.attachments.some((a) => a.path === "inputs/canvas-sketch-v3.png")).toBe(true);
    expect(screen.queryByLabelText("Canvas sketch pad")).toBeNull();
  });

  it("keeps legacy collection fields literal and discards unsafe links", async () => {
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: {
      version: 1, blocks: [
        { id: "list", type: "list", data: { items: [{ title: "[Injected](https://evil.example)", href: "javascript:alert(1)", meta: "<img src=x onerror=alert(1)>" }, null] } },
        { id: "steps", type: "steps", data: { steps: [{ label: "Do the work", status: "doing" }] } },
        { id: "time", type: "timeline", data: { events: [{ label: "Launch", time: "Noon", detail: "Ready" }] } },
        { id: "link", type: "link-card", data: { title: "Safe link", url: "https://example.org/a(b)", description: "Reference" } },
      ],
    } });
    render(<CanvasInspector />);
    expect(await screen.findByText("[Injected](https://evil.example)")).toBeTruthy();
    expect(screen.queryByRole("link", { name: "Injected" })).toBeNull();
    expect(screen.queryByRole("img")).toBeNull();
    expect(screen.getByText("Do the work")).toBeTruthy();
    expect(screen.getByText("Launch")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Safe link" }).getAttribute("href")).toBe("https://example.org/a(b)");
    expect(screen.getByText("Reference")).toBeTruthy();
  });

  it("resolves session images and keeps narrow Canvas tables and legacy Markdown labels readable", async () => {
    const images = [
      ["Relative", "artifacts/portrait one.png"],
      ["Same session", "/api/sessions/s1/files/outputs/latest.png"],
      ["Data image", "data:image/avif;base64,AQID"],
      ["Other session", "/api/sessions/s2/files/image.png"],
      ["Parent path", "../image.png"],
      ["Encoded parent path", "/api/sessions/s1/files/%2e%2e/image.png"],
      ["Backslash", "artifacts\\image.png"],
    ];
    vi.mocked(api.getSessionCanvas).mockResolvedValue({ canvas_cards: {
      version: 1,
      blocks: [
        ...images.map(([alt, src], i) => ({ id: `image-${i}`, type: "image", data: { alt, src } })),
        { id: "kv", type: "kv", data: { pairs: [{ k: "Project Duration", v: "Three days" }] } },
        { id: "table", type: "table", data: { columns: [{ key: "engine", label: "Render Engine" }], rows: [{ engine: "Playwright" }] } },
        { id: "note", type: "markdown", markdown: "[Download](outputs/latest.png)" },
      ],
    } });
    render(<CanvasInspector />);
    const relative = await screen.findByRole("img", { name: "Relative" });
    expect(relative.getAttribute("src")).toBe("/api/sessions/s1/files/artifacts/portrait%20one.png");
    expect(screen.getByRole("img", { name: "Same session" }).getAttribute("src")).toBe("/api/sessions/s1/files/outputs/latest.png");
    expect(screen.getByRole("img", { name: "Data image" }).getAttribute("src")).toBe("data:image/avif;base64,AQID");
    expect(screen.getAllByRole("img")).toHaveLength(3);

    const table = screen.getByRole("table");
    const header = screen.getByRole("columnheader", { name: "Render Engine" });
    const label = screen.getByText("Project Duration");
    expect(table.parentElement?.classList.contains("overflow-x-auto")).toBe(true);
    expect(table.classList.contains("break-normal")).toBe(true);
    expect(header.classList.contains("whitespace-nowrap")).toBe(true);
    expect(label.tagName).toBe("STRONG");
    expect(label.closest("li")).toBeTruthy();
    expect(label.closest("article")?.parentElement?.className).toContain("grid-cols-1");
    expect(label.closest("article")?.parentElement?.className).toContain("@min-[541px]:grid-cols-4");
    fireEvent.click(screen.getByRole("link", { name: "Download" }));
    expect(useAppStore.getState()).toMatchObject({ inspectorTab: "files", selectedFilePath: "outputs/latest.png" });
  });

  it("switches an existing file preview to the artifact selected from chat", async () => {
    vi.stubGlobal("fetch", vi.fn().mockImplementation(async () => new Response("graph TD; A-->B")));
    render(<FilesInspector />);
    fireEvent.click(await screen.findByRole("button", { name: "main.rs" }));
    expect(screen.getByTitle("src/main.rs")).toBeTruthy();
    act(() => useAppStore.getState().openFileInInspector("diagram.mmd"));
    expect(screen.getByTitle("diagram.mmd")).toBeTruthy();
    await screen.findByText("graph TD; A-->B");
  });

  it("renders PDF previews in a full-height flex container instead of a half-page box", async () => {
    vi.mocked(api.listSessionFiles).mockResolvedValue({
      files: [{ path: "reports/summary.pdf", name: "summary.pdf", mime: "application/pdf" }],
    });
    useAppStore.setState({ selectedFilePath: "reports/summary.pdf" });
    render(<FilesInspector />);
    const frame = (await screen.findByTitle("summary.pdf")) as HTMLIFrameElement;
    expect(frame.className).toContain("h-full");
    expect(frame.className).toContain("flex-1");
    expect(frame.className).not.toContain("min-h-96");
    expect(frame.parentElement?.className).toContain("flex");
    expect(frame.parentElement?.className).toContain("flex-col");
    expect(frame.parentElement?.className).toContain("flex-1");
  });
});

describe("browser protocol", () => {
  it("keeps a hidden browser connected and closes both streams with its tab", async () => {
    useAppStore.setState({ inspectorTab: "live", liveMode: "browser", stageTabs: ["browser", "files"] });
    render(<RightInspector />);
    await screen.findByRole("img", { name: "Live browser viewport" });
    const sockets = [...FakeSocket.instances];
    expect(sockets).toHaveLength(2);
    fireEvent.click(screen.getByRole("tab", { name: "Files" }));
    expect(sockets.every((socket) => socket.close.mock.calls.length === 0)).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Close Browser tab" }));
    expect(sockets.every((socket) => socket.close.mock.calls.length === 1)).toBe(true);
    await screen.findByText("1 file");
  });

  it("uses live-ws and input ws, preserves metadata, and sends fenced keyboard/safe-cut clipboard input without duplicate keyup", async () => {
    vi.mocked(api.json).mockResolvedValue({ bindingId: "b1", url: "https://example.org", lockedBy: "agent", tabs: [] });
    const command = vi.spyOn(api, "browserCommand").mockResolvedValue({
      bindingId: "b1",
      lockedBy: "user",
      controlGeneration: 19,
    });
    const writeText = vi.fn().mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error("denied")).mockResolvedValueOnce(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    const { unmount } = render(<LiveInspector />);
    await waitFor(() => expect(api.json).toHaveBeenCalled());
    const liveWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/api/sessions/s1/browser/live-ws"));
    const inputWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/api/sessions/s1/browser/ws"));
    expect(liveWs).toBeTruthy();
    expect(inputWs).toBeTruthy();
    expect(liveWs?.binaryType).toBe("arraybuffer");

    act(() => inputWs?.onopen?.());
    await waitFor(() =>
      expect((screen.getByRole("button", { name: "Take Over" }) as HTMLButtonElement).disabled).toBe(false),
    );
    fireEvent.click(screen.getByRole("button", { name: "Take Over" }));
    await screen.findByRole("button", { name: /Hand Back/i });
    expect(command).toHaveBeenCalledWith(
      "s1",
      "lease",
      expect.objectContaining({ action: "take", bindingId: "b1" }),
    );
    // Generic ownership banner must NOT appear (zero vertical layout shift).
    expect(screen.queryByText(/You are controlling this browser/)).toBeNull();

    act(() =>
      inputWs?.emit(
        JSON.stringify({
          kind: "state",
          state: { frame: { url: "/frame" }, viewport: { width: 800, height: 600 } },
        }),
      ),
    );
    const canvas = screen.getByRole("img", { name: "Live browser viewport" });
    expect(canvas.tagName).toBe("CANVAS");

    fireEvent.keyDown(canvas, { key: "a" });
    fireEvent.keyUp(canvas, { key: "a" });
    fireEvent.keyDown(canvas, { key: "Tab" });
    fireEvent.keyDown(canvas, { key: "c", metaKey: true });
    // Cmd+V must NOT call preventDefault so native paste event fires cleanly.
    const pasteKeyEv = new KeyboardEvent("keydown", { key: "v", metaKey: true, cancelable: true });
    act(() => { canvas.dispatchEvent(pasteKeyEv); });
    expect(pasteKeyEv.defaultPrevented).toBe(false);
    fireEvent.paste(canvas, { clipboardData: { getData: () => "pasted-value" } });

    act(() => {
      inputWs?.emit(JSON.stringify({ kind: "ack", ok: true, clipboard: "copied-value" }));
    });
    expect(writeText).toHaveBeenCalledWith("copied-value");

    // Safe Cmd+X: copies first; if clipboard write fails, text is NOT deleted!
    fireEvent.keyDown(canvas, { key: "x", metaKey: true });
    const cutReq1 = inputWs!.send.mock.calls.map(([p]) => JSON.parse(String(p))).at(-1);
    expect(cutReq1).toMatchObject({ action: "copy", bindingId: "b1", controlGeneration: 19 });
    act(() => {
      inputWs?.emit(JSON.stringify({ kind: "ack", id: cutReq1.id, ok: true, clipboard: "secret-cut" }));
    });
    await screen.findByText(/text was not deleted/i);
    expect(inputWs!.send.mock.calls.map(([p]) => JSON.parse(String(p))).some((m) => m.action === "press" && m.key === "Backspace")).toBe(false);

    // Safe Cmd+X: when clipboard write succeeds, Backspace deletes the selection.
    fireEvent.keyDown(canvas, { key: "x", metaKey: true });
    const cutReq2 = inputWs!.send.mock.calls.map(([p]) => JSON.parse(String(p))).at(-1);
    act(() => {
      inputWs?.emit(JSON.stringify({ kind: "ack", id: cutReq2.id, ok: true, clipboard: "ok-cut" }));
    });
    await waitFor(() => {
      const sentNow = inputWs!.send.mock.calls.map(([p]) => JSON.parse(String(p)));
      expect(sentNow).toContainEqual(expect.objectContaining({ action: "press", key: "Backspace", bindingId: "b1" }));
    });

    const sent = inputWs!.send.mock.calls.map(([payload]) => JSON.parse(String(payload)));
    expect(sent).toContainEqual(
      expect.objectContaining({ action: "type", text: "a", bindingId: "b1", controlGeneration: 19 }),
    );
    expect(sent.some((m) => m.action === "keyup")).toBe(false);
    expect(sent).toContainEqual(
      expect.objectContaining({ action: "press", key: "Tab", bindingId: "b1", controlGeneration: 19 }),
    );
    expect(sent).toContainEqual(
      expect.objectContaining({ action: "copy", bindingId: "b1", controlGeneration: 19 }),
    );
    expect(sent).toContainEqual(
      expect.objectContaining({ action: "type", text: "pasted-value", bindingId: "b1", controlGeneration: 19 }),
    );

    // Disconnect surfaces Reconnecting overlay and stops sending input.
    const callsBeforeClose = inputWs!.send.mock.calls.length;
    act(() => inputWs?.onclose?.());
    expect(await screen.findByText("Reconnecting…")).toBeTruthy();
    fireEvent.keyDown(canvas, { key: "b" });
    expect(inputWs!.send).toHaveBeenCalledTimes(callsBeforeClose);

    unmount();
    expect(liveWs?.close).toHaveBeenCalled();
    expect(inputWs?.close).toHaveBeenCalled();
  });

  it("persists canvas frame across WS ack, meta, and state updates without clearing or unmounting", async () => {
    const drawImage = vi.fn();
    const clearRect = vi.fn();
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
      drawImage,
      clearRect,
    } as unknown as CanvasRenderingContext2D);

    const closeBitmap = vi.fn();
    const createBitmap = vi.fn().mockResolvedValue({
      width: 1280,
      height: 800,
      close: closeBitmap,
    });
    vi.stubGlobal("createImageBitmap", createBitmap);

    render(<LiveInspector />);
    await waitFor(() => expect(api.json).toHaveBeenCalled());
    const liveWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/live-ws"))!;
    const inputWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/ws"))!;

    const jpegBytes = new Uint8Array([0xff, 0xd8, 0xff, 0xd9]).buffer;
    await act(async () => {
      liveWs.emit(jpegBytes);
      await Promise.resolve();
    });

    await waitFor(() => expect(drawImage).toHaveBeenCalledTimes(1));
    expect(closeBitmap).toHaveBeenCalledTimes(1);

    const canvasBefore = screen.getByRole("img", { name: "Live browser viewport" });
    const initialJsonCalls = vi.mocked(api.json).mock.calls.length;

    act(() => {
      inputWs.emit(JSON.stringify({ kind: "ack", id: 1, ok: true, cssCursor: "pointer" }));
      inputWs.emit(
        JSON.stringify({
          kind: "state",
          state: { bindingId: "b2", url: "https://example.org/next", tabs: [] },
        }),
      );
      liveWs.emit(
        JSON.stringify({
          kind: "meta",
          bindingId: "b3",
          url: "https://example.org/after",
          loading: true,
        }),
      );
    });

    const canvasAfter = screen.getByRole("img", { name: "Live browser viewport" });
    expect(canvasAfter).toBe(canvasBefore);
    expect(clearRect).not.toHaveBeenCalled();
    expect((canvasAfter as HTMLCanvasElement).style.cursor).toBe("pointer");
    expect(canvasAfter.className).not.toContain("cursor-crosshair");
    expect(vi.mocked(api.json).mock.calls.length).toBe(initialJsonCalls);
    expect(screen.getByLabelText("Page loading")).toBeTruthy();
  });

  it("emits debounced WS resize in Fit Panel mode via ResizeObserver and immediate resize for presets", async () => {
    let resizeCallback: ResizeObserverCallback | null = null;
    class FakeResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        resizeCallback = cb;
      }
      observe = vi.fn();
      unobserve = vi.fn();
      disconnect = vi.fn();
    }
    vi.stubGlobal("ResizeObserver", FakeResizeObserver);

    render(<LiveInspector />);
    await waitFor(() => expect(api.json).toHaveBeenCalled());
    const inputWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/ws"))!;
    act(() => inputWs.onopen?.());

    act(() => {
      resizeCallback?.(
        [{ contentRect: { width: 920, height: 640 } } as unknown as ResizeObserverEntry],
        {} as ResizeObserver,
      );
    });

    await waitFor(
      () => {
        const sent = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p)));
        expect(sent).toContainEqual(
          expect.objectContaining({
            action: "resize",
            width: 920,
            height: 640,
            mobile: false,
          }),
        );
      },
      { timeout: 1000 },
    );

    fireEvent.click(screen.getByRole("button", { name: "Browser options" }));
    fireEvent.click(await screen.findByRole("button", { name: /Mobile 390/i }));

    const sentAfterPreset = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p)));
    expect(sentAfterPreset).toContainEqual(
      expect.objectContaining({
        action: "resize",
        width: 390,
        height: 844,
        mobile: true,
      }),
    );
  });

  it("renders one agent pointer and action hint without extra cursor effects or LLM activityLabel", async () => {
    useAppStore.setState({
      runsById: {
        s1: {
          ...run([]),
          status: "streaming",
          activityLabel: "Thinking… — Waiting for gpt-6.1-terra to respond",
        },
      },
    });

    render(<LiveInspector />);
    await waitFor(() => expect(api.json).toHaveBeenCalled());
    const liveWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/live-ws"))!;

    // Generic LLM activityLabel must NEVER appear over the browser viewport
    expect(screen.queryByText(/Waiting for gpt-6\.1-terra/i)).toBeNull();
    expect(screen.queryByText(/Thinking/i)).toBeNull();

    act(() => {
      liveWs.emit(
        JSON.stringify({
          kind: "pointer",
          isBrowserStepActive: true,
          cursor: {
            active: true,
            x: 320,
            y: 200,
            viewport_w: 1280,
            viewport_h: 800,
            phase: "clicking",
            click_seq: 1,
            cursor_seq: 1,
            intent: "click",
            label: "Clicking Edit intro",
            updated_ms: Date.now(),
          },
        }),
      );
    });

    const cursorEl = await screen.findByTestId("agent-cursor");
    expect(cursorEl.style.transform).toBe("translate3d(25%, 25%, 0)");
    expect(cursorEl.getAttribute("data-click-seq")).toBe("1");
    expect(screen.getByTestId("agent-cursor-label").textContent).toBe("Clicking Edit intro");
    expect(screen.queryByTestId("agent-cursor-ripple")).toBeNull();
    expect(screen.queryByTestId("agent-cursor-scroll")).toBeNull();
    expect(screen.queryByText(/Waiting for gpt-6\.1-terra/i)).toBeNull();

    // Consecutive clicks update the same pointer.
    act(() => {
      liveWs.emit(
        JSON.stringify({
          kind: "pointer",
          isBrowserStepActive: true,
          cursor: {
            active: true,
            x: 320,
            y: 200,
            viewport_w: 1280,
            viewport_h: 800,
            phase: "clicking",
            click_seq: 2,
            cursor_seq: 2,
            intent: "click",
            label: "Clicking Edit intro",
            updated_ms: Date.now(),
          },
        }),
      );
    });

    expect(screen.getByTestId("agent-cursor").getAttribute("data-click-seq")).toBe("2");
    expect(screen.getByTestId("agent-cursor")).toBe(cursorEl);
  });

  it("reads selectedProfile, switches via promote, dispatches tab_new/tab_close, and supports autoTake + fileChooser", async () => {
    vi.mocked(api.json).mockResolvedValue({
      bindingId: "b1",
      connected: true,
      url: "https://example.com",
      selectedProfile: "chrome",
      discoveredBrowsers: [
        { id: "chrome", name: "Google Chrome" },
        { id: "comet", name: "Comet" },
      ],
      tabs: [{ tabHandle: "t1", title: "Home", url: "https://example.com", active: true }],
      viewport: { width: 1280, height: 800 },
    });
    const command = vi.spyOn(api, "browserCommand").mockResolvedValue({ ok: true });

    render(<LiveInspector />);
    await screen.findByRole("button", { name: "Home" });
    const inputWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/ws"))!;
    act(() => inputWs.onopen?.());

    // New tab (+) and Close tab (x)
    fireEvent.click(screen.getByRole("button", { name: "New tab" }));
    await waitFor(() =>
      expect(command).toHaveBeenCalledWith(
        "s1",
        "action",
        expect.objectContaining({ action: "tab_new" }),
      ),
    );

    fireEvent.click(screen.getByRole("button", { name: "Close Home" }));
    await waitFor(() =>
      expect(command).toHaveBeenCalledWith(
        "s1",
        "action",
        expect.objectContaining({ action: "tab_close", tabHandle: "t1" }),
      ),
    );

    // Toolbar browser switcher reads selectedProfile and sends promote target: profile:<id>
    fireEvent.click(screen.getByRole("button", { name: "Switch browser" }));
    const chromeBtn = await screen.findByRole("button", { name: "Google Chrome" });
    expect(chromeBtn.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Comet" }));
    await waitFor(() =>
      expect(command).toHaveBeenCalledWith(
        "s1",
        "promote",
        expect.objectContaining({ target: "profile:comet" }),
      ),
    );

    // Seamless click-to-interact sends autoTake: true and syncs leaseAcquired + fileChooser from ack
    const canvas = screen.getByRole("img", { name: "Live browser viewport" });
    vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
      left: 0,
      top: 0,
      width: 640,
      height: 400,
      right: 640,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    fireEvent.pointerDown(canvas, { clientX: 320, clientY: 200, button: 0, detail: 1 });
    // Typing immediately after clicking before autoTake ack must queue and flush in order (zero lost chars).
    fireEvent.keyDown(canvas, { key: "h" });
    fireEvent.keyDown(canvas, { key: "i" });
    const sent = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p)));
    expect(sent).toContainEqual(
      expect.objectContaining({
        action: "mousedown",
        x: 640,
        y: 400,
        button: "left",
        clickCount: 1,
        autoTake: true,
      }),
    );

    act(() => {
      inputWs.emit(
        JSON.stringify({
          kind: "ack",
          ok: true,
          leaseAcquired: true,
          controlGeneration: 7,
          fileChooser: { chooserId: "11111111-1111-4111-8111-111111111111", multiple: false },
        }),
      );
    });

    await screen.findByRole("button", { name: "Hand Back" });
    expect(screen.getByRole("button", { name: "Choose file" })).toBeTruthy();
    const typedAfterAck = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).filter((m) => m.action === "type").map((m) => m.text);
    expect(typedAfterAck).toEqual(["h", "i"]);
  });

  it("supports passive inspection wheel scrolling, click autoTake, double-click count, drag-select, and clears errors on ok ack", async () => {
    vi.mocked(api.json).mockResolvedValue({
      bindingId: "b1",
      connected: true,
      owned: false,
      url: "https://jobs.lever.co/example",
      selectedProfile: "chrome",
      tabs: [{ tabHandle: "t1", title: "Lever", url: "https://jobs.lever.co/example", active: true }],
      viewport: { width: 1280, height: 800 },
    });
    render(<LiveInspector />);
    await screen.findByRole("button", { name: "Lever" });
    const inputWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/ws"))!;
    act(() => inputWs.onopen?.());

    // Idle state hides Take Over and permanent Reconnect, and exposes Fit Panel + Native window for external Chrome.
    expect(screen.queryByRole("button", { name: "Take Over" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Reconnect browser" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Browser options" }));
    expect(await screen.findByRole("button", { name: "Fit Panel" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Native window" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reconnect" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Browser options" }));

    const canvas = screen.getByRole("img", { name: "Live browser viewport" });
    vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
      left: 0, top: 0, width: 640, height: 400, right: 640, bottom: 400, x: 0, y: 0, toJSON: () => ({}),
    });

    // Passive wheel inspects without acquiring persistent ownership (inspect: true, no autoTake).
    const wheelEv1 = new WheelEvent("wheel", { clientX: 320, clientY: 200, deltaY: 60, cancelable: true });
    const wheelEv2 = new WheelEvent("wheel", { clientX: 320, clientY: 200, deltaY: 40, cancelable: true });
    act(() => {
      canvas.dispatchEvent(wheelEv1);
      canvas.dispatchEvent(wheelEv2);
    });
    expect(wheelEv1.defaultPrevented).toBe(true);
    await waitFor(() => {
      const sent = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p)));
      const wheelMsg = sent.find((m) => m.action === "wheel");
      expect(wheelMsg).toMatchObject({ action: "wheel", x: 640, y: 400, deltaY: 100, inspect: true });
      expect(wheelMsg.autoTake).toBeUndefined();
    });

    // Clicking/dragging acquires persistent control via autoTake, and rapid second click sends clickCount: 2.
    fireEvent.pointerDown(canvas, { clientX: 100, clientY: 100, button: 0, detail: 0 });
    fireEvent.pointerMove(canvas, { clientX: 140, clientY: 100, buttons: 1 });
    fireEvent.pointerUp(canvas, { clientX: 140, clientY: 100, button: 0, detail: 0 });
    await waitFor(() => {
      const sent = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p)));
      expect(sent).toContainEqual(expect.objectContaining({ action: "move", buttons: 1, autoTake: true }));
    });

    fireEvent.pointerDown(canvas, { clientX: 100, clientY: 100, button: 0, detail: 0 });
    const sentClicks = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).filter((m) => m.action === "mousedown");
    expect(sentClicks.at(-1)).toMatchObject({ action: "mousedown", clickCount: 2 });

    // Error banner can be dismissed and clears automatically on ok ack.
    act(() => {
      inputWs.emit(JSON.stringify({ kind: "ack", ok: false, error: "Temporary hiccup" }));
    });
    expect(await screen.findByText("Temporary hiccup")).toBeTruthy();
    act(() => {
      inputWs.emit(JSON.stringify({ kind: "ack", ok: true, leaseAcquired: true, controlGeneration: 3 }));
    });
    await waitFor(() => expect(screen.queryByText("Temporary hiccup")).toBeNull());
  });

  it("preserves aspect ratio in fit mode when agent switches private browser to a mobile viewport", async () => {
    const origRo = globalThis.ResizeObserver;
    vi.stubGlobal("ResizeObserver", class {
      cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) { this.cb = cb; }
      observe() { this.cb([{ contentRect: { width: 700, height: 700 } } as ResizeObserverEntry], this as unknown as ResizeObserver); }
      disconnect() {}
    });
    vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 780, height: 1688, close: vi.fn() }));
    vi.mocked(api.json).mockResolvedValue({
      bindingId: "b1", connected: true, owned: true, selectedProfile: "private",
      url: "https://kageha.ca", viewport: { width: 390, height: 844 },
      tabs: [{ tabHandle: "t1", title: "Kageha", url: "https://kageha.ca", active: true }],
    });
    render(<LiveInspector />);
    const canvas = await screen.findByRole("img", { name: "Live browser viewport" });
    const liveWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/live-ws"))!;
    act(() => liveWs.emit(new Uint8Array([0xff, 0xd8]).buffer));
    await waitFor(() => {
      const frame = canvas.parentElement as HTMLElement;
      expect(frame.style.width).toBe("316px");
      expect(frame.style.height).toBe("684px");
    });
    vi.stubGlobal("ResizeObserver", origRo);
  });

  it("coalesces hover moves to one in flight and lets clicks preempt queued hover", async () => {
    vi.mocked(api.json).mockResolvedValue({
      bindingId: "b1",
      connected: true,
      owned: true,
      lockedBy: "user",
      controlGeneration: 4,
      url: "https://example.com",
      selectedProfile: "private",
      tabs: [{ tabHandle: "t1", title: "Example", url: "https://example.com", active: true }],
      viewport: { width: 1280, height: 800 },
    });
    render(<LiveInspector />);
    await screen.findByRole("button", { name: "Hand Back" });
    const inputWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/ws"))!;
    act(() => inputWs.onopen?.());

    const canvas = screen.getByRole("img", { name: "Live browser viewport" });
    vi.spyOn(canvas, "getBoundingClientRect").mockReturnValue({
      left: 0, top: 0, width: 640, height: 400, right: 640, bottom: 400, x: 0, y: 0, toJSON: () => ({}),
    });

    // First hover goes out on rAF; while it awaits ack, subsequent hovers coalesce instead of flooding.
    fireEvent.pointerMove(canvas, { clientX: 100, clientY: 100, buttons: 0 });
    await waitFor(() => {
      const moves = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).filter((m) => m.action === "move");
      expect(moves).toHaveLength(1);
    });
    const firstMoveId = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).find((m) => m.action === "move").id;

    fireEvent.pointerMove(canvas, { clientX: 150, clientY: 120, buttons: 0 });
    fireEvent.pointerMove(canvas, { clientX: 200, clientY: 140, buttons: 0 });
    await new Promise((r) => setTimeout(r, 25));
    const movesWhileInFlight = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).filter((m) => m.action === "move");
    expect(movesWhileInFlight).toHaveLength(1);

    // Click immediately preempts any queued hover move and sends mousedown + mouseup with no extra move in between.
    fireEvent.pointerDown(canvas, { clientX: 200, clientY: 140, button: 0, detail: 1 });
    fireEvent.pointerUp(canvas, { clientX: 200, clientY: 140, button: 0, detail: 1 });
    act(() => {
      inputWs.emit(JSON.stringify({ kind: "ack", id: firstMoveId, ok: true }));
    });
    const sent = inputWs.send.mock.calls.map(([p]) => JSON.parse(String(p)));
    expect(sent.filter((m) => m.action === "move")).toHaveLength(1);
    expect(sent.filter((m) => m.action === "mousedown")).toHaveLength(1);
    expect(sent.filter((m) => m.action === "mouseup")).toHaveLength(1);
  });

  it("auto-resizes external Comet/Chrome and private browser to panel size and restores native layout when hidden", async () => {
    const origRo = globalThis.ResizeObserver;
    vi.stubGlobal("ResizeObserver", class {
      cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) { this.cb = cb; }
      observe() { this.cb([{ contentRect: { width: 720, height: 860 } } as ResizeObserverEntry], this as unknown as ResizeObserver); }
      disconnect() {}
    });

    // External Comet tab automatically sends resize for panel dimensions once binding loads after ws.onopen.
    let resolveComet!: (v: Record<string, unknown>) => void;
    vi.mocked(api.json).mockImplementationOnce(() => new Promise((r) => { resolveComet = r; }));
    const { unmount } = render(<LiveInspector />);
    const stage = screen.getByTestId("browser-stage");
    Object.defineProperty(stage, "clientWidth", { configurable: true, value: 720 });
    Object.defineProperty(stage, "clientHeight", { configurable: true, value: 860 });
    const cometWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/ws"))!;
    act(() => cometWs.onopen?.());
    expect(cometWs.send).not.toHaveBeenCalled();

    await act(async () => {
      resolveComet({
        bindingId: "b-comet", connected: true, owned: false, selectedProfile: "comet",
        url: "https://www.linkedin.com/feed/update/1", viewport: { width: 720, height: 860 },
        tabs: [{ tabHandle: "t1", title: "Post | LinkedIn", url: "https://www.linkedin.com/feed/update/1", active: true }],
      });
    });
    await waitFor(() => {
      const resizes = cometWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).filter((m) => m.action === "resize");
      expect(resizes.at(-1)).toMatchObject({ action: "resize", width: 720, height: 860, mobile: false });
    });

    // Switching away from the Kageha tab restores Comet to native window size, and returning re-fits automatically.
    const vis = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    expect(cometWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).at(-1)).toMatchObject({ action: "layout", mode: "native" });

    vis.mockReturnValue("visible");
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    expect(cometWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).at(-1)).toMatchObject({ action: "resize", width: 720, height: 860, mobile: false });

    // Selecting Native window in Browser options explicitly restores native layout.
    fireEvent.click(screen.getByRole("button", { name: "Browser options" }));
    fireEvent.click(await screen.findByRole("button", { name: "Native window" }));
    expect(cometWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).at(-1)).toMatchObject({ action: "layout", mode: "native" });
    unmount();

    // Private browser also resizes automatically once binding resolves after ws.onopen.
    let resolvePriv!: (v: Record<string, unknown>) => void;
    vi.mocked(api.json).mockImplementationOnce(() => new Promise((r) => { resolvePriv = r; }));
    FakeSocket.instances.length = 0;
    render(<LiveInspector />);
    const privStage = screen.getByTestId("browser-stage");
    Object.defineProperty(privStage, "clientWidth", { configurable: true, value: 680 });
    Object.defineProperty(privStage, "clientHeight", { configurable: true, value: 820 });
    const privWs = FakeSocket.instances.find((ws) => String(ws.url).endsWith("/browser/ws"))!;
    act(() => privWs.onopen?.());
    await act(async () => {
      resolvePriv({
        bindingId: "b-priv", connected: true, owned: true, selectedProfile: "private",
        url: "https://example.com", viewport: { width: 1280, height: 800 },
        tabs: [{ tabHandle: "p1", title: "Example", url: "https://example.com", active: true }],
      });
    });
    await waitFor(() => {
      const resizes = privWs.send.mock.calls.map(([p]) => JSON.parse(String(p))).filter((m) => m.action === "resize");
      expect(resizes.at(-1)).toMatchObject({ action: "resize", width: 680, height: 820, mobile: false });
    });

    vis.mockRestore();
    vi.stubGlobal("ResizeObserver", origRo);
  });

  it("supports Watch-Me-Once Teach recording strip, live step updates, and Finish & Save Skill", async () => {
    const sendSpy = vi.fn().mockResolvedValue(true);
    useAppStore.setState({ sendMessage: sendSpy });
    vi.mocked(api.json).mockResolvedValueOnce({
      bindingId: "b-teach", connected: true, owned: true, selectedProfile: "private",
      url: "https://portal.example/dashboard", viewport: { width: 1280, height: 800 },
      tabs: [{ tabHandle: "t1", title: "Portal", url: "https://portal.example/dashboard", active: true }],
    });
    vi.spyOn(api, "browserCommand").mockImplementation(async (_sid, op, body) => {
      if (op === "teach" && body?.action === "start") {
        return { bindingId: "b-teach", connected: true, owned: true, lockedBy: "user", controlGeneration: 3, teaching: { active: true, steps: 1, redacted: 0, seconds: 0 } };
      }
      if (op === "teach" && body?.action === "finish") {
        return {
          bindingId: "b-teach", connected: true, owned: true, lockedBy: null, controlGeneration: null, teaching: null,
          teachingTrace: { steps: 2, redacted: 1, events: [{ kind: "navigate", url: "https://portal.example/dashboard" }, { kind: "click", tag: "button", role: "button", name: "Export CSV" }] },
        };
      }
      return { bindingId: "b-teach", connected: true, owned: true };
    });

    render(<LiveInspector />);
    const ws = FakeSocket.instances.find((s) => String(s.url).endsWith("/browser/ws"))!;
    act(() => ws.onopen?.());
    const teachBtn = await screen.findByRole("button", { name: "Teach skill" });
    fireEvent.click(teachBtn);
    await screen.findByText(/Teaching · 1 step/);

    // WS ack + live-ws meta updates tick live step & redaction counters immediately.
    act(() => ws.emit(JSON.stringify({ kind: "ack", id: 1, ok: true, teaching: { active: true, steps: 2, redacted: 1, seconds: 5 } })));
    await screen.findByText(/Teaching · 2 steps · 1 redacted/);
    const liveWs = FakeSocket.instances.find((s) => String(s.url).endsWith("/browser/live-ws"))!;
    act(() => liveWs.emit(JSON.stringify({ kind: "meta", url: "https://portal.example/billing", teaching: { active: true, steps: 3, redacted: 1, seconds: 7 } })));
    await screen.findByText(/Teaching · 3 steps · 1 redacted/);

    const goalInput = screen.getByLabelText("Teaching goal");
    fireEvent.change(goalInput, { target: { value: "Export monthly billing CSV" } });
    fireEvent.keyDown(goalInput, { key: "Enter" });
    await waitFor(() => expect(sendSpy).toHaveBeenCalledTimes(1));
    const [prompt, opts] = sendSpy.mock.calls[0] as [string, { sessionId: string }];
    expect(opts.sessionId).toBe("s1");
    expect(prompt).toContain("teach-from-demonstration");
    expect(prompt).toContain("Goal: Export monthly billing CSV");
    expect(prompt).toContain("Export CSV");
  });

  it("hides Teach skill and keeps Browser address disabled until a browser is launched", async () => {
    vi.mocked(api.json).mockResolvedValueOnce({
      bindingId: "s1:empty:0", connected: false, owned: true, selectedProfile: "private", tabs: [],
    });
    render(<LiveInspector />);
    const ws = FakeSocket.instances.find((s) => String(s.url).endsWith("/browser/ws"))!;
    act(() => ws.onopen?.());
    await screen.findByRole("button", { name: /Launch browser/i });
    expect(screen.queryByRole("button", { name: "Teach skill" })).toBeNull();
    expect((screen.getByLabelText("Browser address") as HTMLInputElement).disabled).toBe(true);
  });
});

describe("worker tree", () => {
  it("keeps workers delegated by the current session flush and formats their results", () => {
    useAppStore.setState({ runsById: { s1: run([
      { id: "current", name: "Current worker", child_chat: "s1", parent_chat: "parent" },
      { id: "a", name: "Research", child_chat: "a", parent_chat: "s1", parent_job_id: "current",
        result: { message: "### Findings\n\n**Complete**" } },
      { id: "b", name: "Review", child_chat: "b", parent_chat: "s1", parent_job_id: "current" },
      { id: "c", name: "Verify", child_chat: "c", parent_chat: "a", parent_job_id: "a" },
    ]) } });
    render(<SubagentsInspector />);
    const research = screen.getByRole("button", { name: "Research" }).closest("li");
    const review = screen.getByRole("button", { name: "Review" }).closest("li");
    const current = screen.getByRole("button", { name: "Current worker" }).closest("li");
    expect(research?.parentElement).toBe(review?.parentElement);
    expect(research?.parentElement).toBe(current?.parentElement);
    expect(research?.contains(screen.getByRole("button", { name: "Verify" }))).toBe(true);
    fireEvent.click(screen.getByText("Result", { selector: "summary" }));
    expect(screen.getByRole("heading", { name: "Findings" })).toBeTruthy();
    expect(screen.getByText("Complete", { selector: "strong" })).toBeTruthy();
  });

  it("keeps cycles visible, opens child chats, and handles worker approvals", async () => {
    const decide = vi.spyOn(api, "decideApproval").mockResolvedValue({ ok: true });
    const open = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({ openSession: open, runsById: { s1: { ...run([
      { id: "a", name: "Research", parent_chat: "chat-b", child_chat: "chat-a", objective: "Find evidence", pending_approval: { approval_id: "ap", detail: "Read source" } },
      { id: "b", name: "Review", parent_chat: "chat-a", child_chat: "chat-b", status: "running" },
    ]), pendingApproval: { approval_id: "parent-ap", action: "shell", detail: "Parent request" } } } });
    render(<SubagentsInspector />);
    expect(screen.getByText("Find evidence")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Review" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await waitFor(() => expect(decide).toHaveBeenCalledWith("ap", true, "once", undefined));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Approve" })).toBeNull());
    expect(useAppStore.getState().runsById.s1?.pendingApproval?.approval_id).toBe("parent-ap");
    fireEvent.click(screen.getByRole("button", { name: "Research" }));
    await waitFor(() => expect(open).toHaveBeenCalledWith("chat-a"));
  });
});


describe("environment commands and recovery", () => {
  it("stops the Linux computer from overflow without embedding diagnostics", async () => {
    const machine = vi.spyOn(api, "machineCommand").mockResolvedValue({ message: "Stopped" });
    useAppStore.setState({ inspectorTab: "live", liveMode: "docker", stageTabs: ["docker"] });
    render(<RightInspector />);
    fireEvent.click(screen.getByRole("button", { name: "Computer options" }));
    fireEvent.click(await screen.findByRole("button", { name: "Stop workstation" }));
    await waitFor(() => expect(machine).toHaveBeenCalledWith("s1", "/machine stop"));
    expect(screen.queryByText("Stopped")).toBeNull();
    expect(screen.queryByRole("button", { name: "Diagnose" })).toBeNull();
  });

  it("renders agent-driven browser, computer WS JPEG, and Linux desktop preview viewports", async () => {
    const create = vi.fn().mockReturnValue("blob:mac-frame");
    const revoke = vi.fn();
    vi.stubGlobal("URL", class extends URL {
      static createObjectURL = create;
      static revokeObjectURL = revoke;
    });

    // 1. Agent driving Browser — only Browser tab appears in the dynamic strip, canvas renders without floating LLM pill
    vi.mocked(api.json).mockResolvedValue({ bindingId: "b1", url: "https://example.com", lockedBy: "agent", tabs: [] });
    useAppStore.setState({ inspectorOpen: true, inspectorTab: "live", liveMode: "browser", stageTabs: ["browser"], agentActiveSurface: "browser" });
    render(<RightInspector />);
    expect(screen.getByRole("tab", { name: "Browser" })).toBeTruthy();
    expect(screen.queryByRole("tab", { name: "Files" })).toBeNull();
    await screen.findByRole("img", { name: "Live browser viewport" });
    expect(screen.queryByText("Agent controlling…")).toBeNull();

    // 2. Agent switches to macOS Computer & streams binary JPEG frame
    vi.mocked(api.getComputerState).mockResolvedValue({
      provider: "local_mac",
      available: true,
      connected: true,
      lockedBy: "agent",
      app: "Finder",
    });
    act(() => useAppStore.setState({ liveMode: "computer", stageTabs: ["browser", "computer"], agentActiveSurface: "computer" }));
    await screen.findByText("Agent controlling desktop…");
    const compWs = FakeSocket.instances.find((ws) => String(ws.url).includes("/computer/ws"));
    expect(compWs).toBeTruthy();

    const packet = new Uint8Array(29 + 4 + 2);
    const view = new DataView(packet.buffer);
    view.setUint8(0, 1); // version
    view.setUint8(1, 0x05); // keyframe | jpeg
    view.setUint16(10, 1280, false);
    view.setUint16(12, 720, false);
    view.setUint8(22, 4); // "jpeg"
    view.setUint16(23, 0, false);
    view.setUint32(25, 2, false);
    packet.set([106, 112, 101, 103, 0xff, 0xd8], 29);
    act(() => compWs?.emit(packet.buffer));
    expect((await screen.findByAltText("Live computer viewport")).getAttribute("src")).toBe("blob:mac-frame");

    // 3. Agent switches to Linux / Docker Desktop & renders live preview + supports Take Over
    vi.mocked(api.getComputerState).mockResolvedValue({
      provider: "docker_desktop",
      available: true,
      connected: true,
      agentAccess: true,
      lockedBy: "agent",
    });
    vi.mocked(api.getComputerPreview).mockResolvedValue({
      status: "ok",
      frame_id: "f:1:1280:720:panel:gen1",
      result: {
        width: 1280,
        height: 720,
        image: { mime_type: "image/jpeg", data: "AQID" },
      },
    });
    const op = vi.spyOn(api, "computerOp").mockResolvedValue({
      provider: "docker_desktop",
      available: true,
      connected: true,
      agentAccess: true,
      lockedBy: "user",
      userControl: true,
    });
    act(() => useAppStore.setState({ liveMode: "docker", stageTabs: ["browser", "computer", "docker"], agentActiveSurface: "docker", liveVersion: 2 }));
    const linuxImg = await screen.findByAltText("Live Linux desktop viewport");
    expect(linuxImg.getAttribute("src")).toBe("data:image/jpeg;base64,AQID");
    fireEvent.click(screen.getByRole("button", { name: "Take Over" }));
    await screen.findByRole("button", { name: "Hand Back" });
    expect(op).toHaveBeenCalledWith("s1", "lease", { action: "take" }, "docker_desktop");
  });

  it("retains an approval after failure so it can be retried or denied", async () => {
    const decide = vi.spyOn(api, "decideApproval")
      .mockRejectedValueOnce(new Error("Approval service unavailable"))
      .mockResolvedValueOnce({ ok: true });
    useAppStore.setState({
      runsById: {
        s1: run([{
          id: "worker",
          name: "Build",
          pending_approval: { approval_id: "ap-retry", detail: "Run build" },
        }]),
      },
    });
    render(<SubagentsInspector />);
    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    await screen.findByText("Approval service unavailable");
    fireEvent.click(screen.getByRole("button", { name: "Deny" }));
    await waitFor(() => expect(decide).toHaveBeenLastCalledWith("ap-retry", false, "once", undefined));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Deny" })).toBeNull());
  });

  it("deduplicates Thinking status in DesktopStage, treats interruptionReason as user-held, and allows dismissing LiveError", async () => {
    vi.spyOn(api, "getComputerState").mockResolvedValue({
      provider: "local_mac",
      available: true,
      connected: true,
      lockedBy: "agent",
      app: "DeepAI Code",
    });
    vi.spyOn(api, "computerOp").mockRejectedValueOnce(new Error("helper returned no complete valid response"));
    useAppStore.setState({
      activeSessionId: "s1",
      liveMode: "computer",
      agentActiveSurface: "computer",
      runsById: {
        s1: {
          ...run([]),
          activityLabel: "Thinking… — Thinking…",
        },
      },
    });

    const { rerender } = render(<LiveInspector mode="computer" />);
    await screen.findByText("Thinking…");
    expect(screen.queryByText(/Thinking… — Thinking…/)).toBeNull();

    // Triggering a failed lease surfaces a dismissible error banner.
    fireEvent.click(screen.getByRole("button", { name: "Take Over" }));
    await screen.findByText("helper returned no complete valid response");
    fireEvent.click(screen.getByRole("button", { name: "Dismiss error" }));
    expect(screen.queryByText("helper returned no complete valid response")).toBeNull();

    // When backend reports an interruptionReason, DesktopStage shows Hand Back even if lockedBy is null.
    vi.mocked(api.getComputerState).mockResolvedValue({
      provider: "local_mac",
      available: true,
      connected: true,
      lockedBy: null,
      interruptionReason: "human_input",
    });
    act(() => {
      useAppStore.setState((s) => ({ liveVersion: s.liveVersion + 1 }));
    });
    rerender(<LiveInspector mode="computer" />);
    await screen.findByRole("button", { name: "Hand Back" });
  });

  it("supports unified 1-click native window switch, first-launch search, and Safari AppleScript browsers", async () => {
    vi.mocked(api.json).mockResolvedValue({
      bindingId: "b1",
      connected: true,
      url: "https://mail.example.com",
      selectedProfile: "chrome",
      canOpenWindow: true,
      presentation: "panel",
      discoveredBrowsers: [
        { id: "chrome", name: "Google Chrome", transport: "cdp" },
        { id: "safari", name: "Safari", transport: "applescript" },
      ],
      tabs: [{ tabHandle: "t1", title: "Inbox", url: "https://mail.example.com", active: true }],
      viewport: { width: 1280, height: 800 },
    });
    const command = vi.spyOn(api, "browserCommand").mockResolvedValue({
      bindingId: "b1",
      connected: true,
      selectedProfile: "chrome",
      canOpenWindow: true,
      presentation: "window",
      lockedBy: "user",
      controlGeneration: 4,
      tabs: [{ tabHandle: "t1", title: "Inbox", url: "https://mail.example.com", active: true }],
    });

    render(<LiveInspector />);
    const switchBtn = await screen.findByRole("button", { name: "Switch to Google Chrome" });
    fireEvent.click(switchBtn);
    await waitFor(() =>
      expect(command).toHaveBeenCalledWith(
        "s1",
        "lease",
        expect.objectContaining({ action: "take", presentation: "window", tabHandle: "t1" }),
      ),
    );
    // Unified Window button transitions to "Show Google Chrome window" ("In Google Chrome") with zero generic banner.
    expect(await screen.findByRole("button", { name: "Show Google Chrome window" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Focus" })).toBeNull();
    expect(screen.queryByText(/You have control in Google Chrome/)).toBeNull();
    expect(screen.getByRole("button", { name: "Hand Back" })).toBeTruthy();

    // First-launch empty browser enables the address bar and turns search queries into real search URLs.
    cleanup();
    vi.mocked(api.json).mockResolvedValue({
      bindingId: "private:empty:0",
      connected: true,
      selectedProfile: "private",
      tabs: [],
    });
    render(<LiveInspector />);
    const addressInput = (await screen.findByRole("textbox", { name: "Browser address" })) as HTMLInputElement;
    await waitFor(() => expect(addressInput.disabled).toBe(false));
    fireEvent.change(addressInput, { target: { value: "tokyo flights" } });
    fireEvent.submit(addressInput.closest("form")!);
    await waitFor(() =>
      expect(command).toHaveBeenCalledWith(
        "s1",
        "action",
        expect.objectContaining({ action: "navigate", url: "https://www.google.com/search?q=tokyo%20flights" }),
      ),
    );

    // Safari / AppleScript native-first stage renders snapshot + single Refresh snapshot (no duplicate Switch button).
    cleanup();
    vi.mocked(api.json).mockResolvedValue({
      bindingId: "empty:0",
      connected: true,
      url: "https://apple.com",
      selectedProfile: "safari",
      externalTransport: "applescript",
      externalPreviewUrl: "/api/sessions/s1/files/artifacts/browser/panel-1.jpg",
      canOpenWindow: true,
      presentation: "panel",
      discoveredBrowsers: [{ id: "safari", name: "Safari", transport: "applescript" }],
      tabs: [{ tabHandle: "1:1", title: "Apple", url: "https://apple.com", active: true }],
    });
    render(<LiveInspector />);
    const img = await screen.findByRole("img", { name: "Safari window snapshot" });
    expect(img.getAttribute("src")).toContain("panel-1.jpg");
    expect(screen.getAllByRole("button", { name: "Switch to Safari" })).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Refresh snapshot" }));
    await waitFor(() =>
      expect(command).toHaveBeenCalledWith(
        "s1",
        "action",
        expect.objectContaining({ action: "reload" }),
      ),
    );
  });
});

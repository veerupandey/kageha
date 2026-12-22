import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SpatialLayer, formatSpatialPrefix, parseSpatialPrefix } from "./SpatialLayer";
import { Composer } from "../chat/Composer";
import { useAppStore } from "../../store/appStore";
import { api } from "../../lib/api";
import { makeRun, mockRect } from "../../testHelpers";

const ptr = (x: number, y: number, opts: Partial<PointerEventInit> = {}) => ({
  pointerId: 1, isPrimary: true, pointerType: "mouse", button: 0, clientX: x, clientY: y, ...opts,
});
const tap = (el: Element, x: number, y: number, opts?: Partial<PointerEventInit>) => {
  fireEvent.pointerDown(el, ptr(x, y, opts));
  fireEvent.pointerUp(el, ptr(x, y, opts));
};

beforeEach(() => useAppStore.setState({ spatialArmed: false, spatialTargets: [], agentEcho: null, inspectorMode: "default" }));
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

describe("SpatialLayer (Point + Link + Echo)", () => {
  it("points at a semantic target without triggering underlying clicks, then links a 2nd target with an SVG beam", () => {
    const onBtn = vi.fn();
    render(
      <div>
        <article data-block-id="rev_chart" data-block-title="Quarterly revenue" data-board-version="42">
          <button type="button" onClick={onBtn}>Delete card</button>
        </article>
        <div data-file-path="workspace/sales.csv">sales.csv</div>
        <SpatialLayer />
      </div>,
    );
    const btn = screen.getByRole("button", { name: "Delete card" });
    mockRect(document.querySelector("[data-block-id='rev_chart']")!, { left: 100, top: 100, width: 320, height: 220 });
    const file = document.querySelector("[data-file-path='workspace/sales.csv']")!;
    mockRect(file, { left: 520, top: 140, width: 180, height: 40 });

    act(() => useAppStore.getState().setSpatialArmed(true));
    tap(btn, 390, 130);
    fireEvent.click(btn);
    expect(onBtn).not.toHaveBeenCalled();
    expect(useAppStore.getState().spatialTargets).toHaveLength(1);
    expect(formatSpatialPrefix(useAppStore.getState().spatialTargets)).toContain('Canvas block `rev_chart` ("Quarterly revenue") (upper-right, board v42)');
    expect(document.querySelectorAll("[data-spatial-bracket='cyan']")).toHaveLength(1);

    tap(file, 560, 155, { pointerId: 2, pointerType: "touch" });
    expect(useAppStore.getState().spatialTargets).toHaveLength(2);
    expect(useAppStore.getState().spatialArmed).toBe(false);
    expect(screen.getByTestId("spatial-link-beam")).toBeTruthy();
    expect(formatSpatialPrefix(useAppStore.getState().spatialTargets)).toMatch(/^I'm linking 1\) Canvas block `rev_chart`.* and 2\) File `workspace\/sales\.csv`/);
  });

  it("cancels touch selection on scroll drift (>7px) and ignores clicks during drag shield or sketch mode", () => {
    render(<div><article data-block-id="b1" data-block-title="Card 1" /><div data-canvas-drag-shield="" /><SpatialLayer /></div>);
    const card = document.querySelector("[data-block-id='b1']")!;
    mockRect(card, { left: 20, top: 20, width: 200, height: 120 });
    act(() => useAppStore.getState().setSpatialArmed(true));

    tap(card, 50, 50);
    expect(useAppStore.getState().spatialTargets).toHaveLength(0);

    document.querySelector("[data-canvas-drag-shield]")?.remove();
    fireEvent.pointerDown(card, ptr(50, 50, { pointerId: 2, pointerType: "touch" }));
    fireEvent.pointerMove(card, ptr(50, 75, { pointerId: 2, pointerType: "touch" }));
    fireEvent.pointerUp(card, ptr(50, 75, { pointerId: 2, pointerType: "touch" }));
    expect(useAppStore.getState().spatialTargets).toHaveLength(0);
  });

  it("flashes violet Echo brackets only on live agent commands (never replay) and clears after 1400ms", () => {
    vi.useFakeTimers();
    render(<div><article data-block-id="kpi_live" data-block-title="Live KPI" /><SpatialLayer /></div>);
    mockRect(document.querySelector("[data-block-id='kpi_live']")!, { left: 40, top: 60, width: 240, height: 150 });

    act(() => useAppStore.getState().applyUiCommand({ action: "focus", surface: "canvas", block_id: "kpi_live" }, "t1", false));
    expect(document.querySelector("[data-spatial-bracket='violet']")).toBeNull();

    act(() => useAppStore.getState().applyUiCommand({ action: "focus", surface: "canvas", block_id: "kpi_live" }, "t2", true));
    expect(document.querySelector("[data-spatial-bracket='violet']")?.textContent).toContain("Kageha");

    act(() => { vi.advanceTimersByTime(950); });
    expect(document.querySelector("[data-spatial-bracket='violet']")).toBeTruthy();
    act(() => { vi.advanceTimersByTime(500); });
    expect(document.querySelector("[data-spatial-bracket='violet']")).toBeNull();
  });

  it("supports one-gesture mouse Alt+Drag to Link, tap-to-toggle, Link 2nd pill, and clean parseSpatialPrefix round-trips", () => {
    useAppStore.setState({ activeSessionId: "s1", composerDrafts: {}, runsById: {} });
    render(
      <div>
        <article data-block-id="card_1" data-block-title="Q4 Revenue" data-board-version="3" />
        <div data-file-path="outputs/regional.csv">regional.csv</div>
        <Composer /><SpatialLayer />
      </div>,
    );
    const card = document.querySelector("[data-block-id='card_1']")!, file = document.querySelector("[data-file-path='outputs/regional.csv']")!;
    mockRect(card, { left: 40, top: 60, width: 260, height: 160 });
    mockRect(file, { left: 420, top: 80, width: 180, height: 40 });

    fireEvent.pointerDown(card, ptr(80, 90, { altKey: true }));
    fireEvent.pointerMove(file, ptr(450, 95));
    expect(screen.getByTestId("spatial-link-beam")).toBeTruthy();
    fireEvent.pointerUp(file, ptr(450, 95, { altKey: true }));
    expect(useAppStore.getState().spatialTargets.map((t) => t.id)).toEqual(["card_1", "outputs/regional.csv"]);

    tap(file, 450, 95, { pointerId: 2, altKey: true });
    expect(useAppStore.getState().spatialTargets.map((t) => t.id)).toEqual(["card_1"]);
    fireEvent.click(screen.getByRole("button", { name: /Link 2nd/i }));
    expect(useAppStore.getState().spatialArmed).toBe(true);

    expect(parseSpatialPrefix('I\'m linking 1) Canvas block `q4_revenue` ("Q4 Revenue") (board v3) and 2) File `outputs/regional.csv`.\n\nCompare both')).toEqual({
      refs: [{ kind: "block", id: "q4_revenue", label: "Q4 Revenue" }, { kind: "file", id: "outputs/regional.csv", label: "regional.csv" }],
      body: "Compare both",
    });
    expect(parseSpatialPrefix("Just a regular message.")).toEqual({ refs: [], body: "Just a regular message." });
  });

  it("supports desktop Alt+Click quick-point while ignoring inputs and wires Composer send + steer", async () => {
    const sendMessage = vi.fn().mockResolvedValue(true), steerMessage = vi.fn().mockResolvedValue(undefined);
    useAppStore.setState({
      activeSessionId: "s1", composerDrafts: {}, runsById: {},
      models: { models: ["m1"], all: [{ id: "m1", display_name: "GPT-5", ready: true }], default: "m1" },
      selectedModel: "m1", sendMessage, steerMessage,
    });
    render(
      <div>
        <article data-block-id="card_a" data-block-title="Revenue KPI" />
        <div data-file-path="outputs/q4.csv">q4.csv</div>
        <input aria-label="Filter" />
        <Composer /><SpatialLayer />
      </div>,
    );
    const card = document.querySelector("[data-block-id='card_a']")!, file = document.querySelector("[data-file-path='outputs/q4.csv']")!;
    mockRect(card, { left: 40, top: 40, width: 240, height: 150 });
    mockRect(file, { left: 400, top: 40, width: 160, height: 36 });

    tap(screen.getByRole("textbox", { name: "Filter" }), 50, 50, { altKey: true });
    expect(useAppStore.getState().spatialTargets).toHaveLength(0);

    tap(card, 80, 80, { pointerId: 2, altKey: true });
    tap(file, 430, 55, { pointerId: 3, altKey: true });
    expect(screen.getAllByTestId("spatial-chip")).toHaveLength(2);

    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "Reconcile these two" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send message" })); });
    expect(sendMessage).toHaveBeenCalledWith(expect.stringContaining('I\'m linking 1) Canvas block `card_a` ("Revenue KPI")'), expect.objectContaining({ sessionId: "s1" }));
    expect(sendMessage.mock.calls[0][0]).toContain("Reconcile these two");
    expect(useAppStore.getState().spatialTargets).toHaveLength(0);

    act(() => {
      useAppStore.setState({ runsById: { s1: makeRun({ status: "streaming", turnId: "t1" }) } });
      useAppStore.getState().addSpatialTarget({ kind: "block", id: "card_a", label: "Revenue KPI", selector: '[data-block-id="card_a"]' });
    });
    steerMessage.mockRejectedValueOnce(new Error("network"));
    fireEvent.change(input, { target: { value: "Use Q4 instead" } });
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send steer" })); });
    expect(useAppStore.getState().spatialTargets).toHaveLength(1);

    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Send steer" })); });
    expect(steerMessage).toHaveBeenLastCalledWith(expect.stringContaining('I\'m pointing at Canvas block `card_a` ("Revenue KPI").\n\nUse Q4 instead'), expect.any(Object));
    expect(useAppStore.getState().spatialTargets).toHaveLength(0);
  });

  it("captures an OS desktop window via Point -> Desktop, pins its crop thumbnail, and round-trips desktop prefix", async () => {
    const capSpy = vi.spyOn(api, "captureDesktopPoint").mockResolvedValueOnce({
      ok: true,
      cancelled: false,
      capture: {
        id: "dp_88",
        window_id: 88,
        app: "Chrome",
        title: "Pricing Table",
        rect: [10, 20, 640, 400],
        preview_url: "/api/sessions/s1/files/content?path=inputs/desktop-point-1.png",
        attachment: { id: "att1", name: "desktop-point-1.png", path: "inputs/desktop-point-1.png", size: 1200, mime_type: "image/png" },
      },
    });
    useAppStore.setState({ activeSessionId: "s1", composerDrafts: {}, runsById: {}, spatialArmed: true });
    render(<div><Composer /><SpatialLayer /></div>);

    await act(async () => { fireEvent.click(screen.getByRole("button", { name: /Desktop/i })); });
    expect(capSpy).toHaveBeenCalledWith("s1");

    const targets = useAppStore.getState().spatialTargets;
    expect(targets).toHaveLength(1);
    expect(targets[0]).toMatchObject({ kind: "desktop", id: "dp_88", windowId: 88, app: "Chrome", title: "Pricing Table" });
    expect(useAppStore.getState().composerDrafts.s1?.attachments).toHaveLength(1);
    expect(screen.getByTestId("spatial-chip").querySelector("img")?.getAttribute("src")).toContain("desktop-point-1.png");

    const formatted = formatSpatialPrefix(targets);
    expect(formatted).toContain('Desktop window `Chrome` ("Pricing Table", window_id=88, rect=10,20,640x400, capture=`inputs/desktop-point-1.png`)');
    expect(parseSpatialPrefix(`${formatted}\n\nHighlight the cheapest tier`)).toEqual({
      refs: [{ kind: "desktop", id: "Chrome", label: "Chrome · Pricing Table" }],
      body: "Highlight the cheapest tier",
    });
  });
});

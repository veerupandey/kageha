import "@testing-library/jest-dom/vitest";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ComputerState } from "../api/types";
import { api } from "../api/client";
import { useAppStore } from "../store";
import { ComputerPanel } from "./ComputerPanel";

vi.mock("../api/client", () => ({
  api: vi.fn(),
}));

const computerState: ComputerState = {
  sessionId: "session-1",
  provider: "local_mac",
  available: true,
  connected: true,
  app: "Notes",
  lastAction: "launch",
  agentBound: true,
  lockedBy: "agent",
  canControl: false,
  frameVersion: 4,
  frame: {
    path: "artifacts/computer/live/user_current.png",
    thumb_path: "artifacts/computer/thumbs/user_current.jpg",
    action: "launch",
    width: 900,
    height: 620,
  },
};

describe("ComputerPanel live preview", () => {
  beforeEach(() => {
    vi.mocked(api).mockResolvedValue(computerState);
    useAppStore.setState({
      sessionId: "session-1",
      runStatus: "running",
      computerPanelMode: "expanded",
      messages: [],
    });
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    useAppStore.setState({ sessionId: null, messages: [] });
  });

  it("requires an explicit operator gesture after human intervention", async () => {
    vi.mocked(api).mockResolvedValue({...computerState,runtime:"rust",lockedBy:"user",canControl:true,interruptionReason:"human_input"});
    render(<ComputerPanel />);
    expect(await screen.findByText("Paused because you used the mouse or keyboard.")).toBeInTheDocument();
    expect(vi.mocked(api).mock.calls.some(([path])=>String(path).endsWith("/lease"))).toBe(false);
    fireEvent.click(screen.getByRole("button",{name:"Resume manual control"}));
    await waitFor(()=>expect(vi.mocked(api).mock.calls.some(([path,options])=>String(path).endsWith("/lease") && options?.body === JSON.stringify({action:"take"}))).toBe(true));
  });

  it("shows the latest captured app frame", async () => {
    render(<ComputerPanel />);

    await waitFor(() => {
      expect(screen.getByAltText("Live desktop")).toHaveAttribute(
        "src",
        "/api/sessions/session-1/files/artifacts/computer/live/user_current.png?v=4",
      );
    });
  });

  it("retries an empty Mac browser list and selects the exact window without its find overlay", async () => {
    let windowRequests = 0;
    vi.mocked(api).mockImplementation(async path => {
      if (!String(path).endsWith("/browser-windows")) return computerState;
      if (++windowRequests === 1) return { windows: [] };
      return { windows: [
        { pid: 7, windowId: 8, browser: "Comet", title: "LinkedIn" },
        { pid: 7, windowId: 9, browser: "Comet", title: "Find in page\n    LinkedIn" },
      ] };
    });
    render(<ComputerPanel chooseMacBrowser />);
    const picker = await screen.findByRole("combobox", { name: "Open Mac browser windows" });
    expect(screen.getByRole("option", { name: "Comet · LinkedIn" })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: /Find in page/ })).toBeNull();
    fireEvent.change(picker, { target: { value: "7:8" } });
    await waitFor(() => expect(vi.mocked(api)).toHaveBeenCalledWith(
      "/api/sessions/session-1/computer/start",
      expect.objectContaining({ body: JSON.stringify({ pid: 7, window_id: 8 }) }),
    ));
  });

  it("lets the user switch Mac windows while a preview read is pending", async () => {
    let finishPreview!: (value: unknown) => void;
    const preview = new Promise(resolve => { finishPreview = resolve; });
    const state: ComputerState = { ...computerState, previewAvailable: true };
    vi.mocked(api).mockImplementation(async path => {
      if (String(path).endsWith("/preview")) return preview;
      if (String(path).endsWith("/browser-windows")) {
        return { windows: [{ pid: 7, windowId: 8, browser: "Chrome", title: "LinkedIn" }] };
      }
      return state;
    });
    render(<ComputerPanel chooseMacBrowser />);
    const picker = await screen.findByRole("combobox", { name: "Open Mac browser windows" });
    expect(api).toHaveBeenCalledWith("/api/sessions/session-1/computer/preview");
    fireEvent.change(picker, { target: { value: "7:8" } });
    await waitFor(() => expect(api).toHaveBeenCalledWith(
      "/api/sessions/session-1/computer/start",
      expect.objectContaining({ body: JSON.stringify({ pid: 7, window_id: 8 }) }),
    ));
    await act(async () => finishPreview({ status: "error" }));
  });

  it("shows the Linux cursor only on the matching desktop generation and hides it on takeover", async () => {
    let state: ComputerState = {
      ...computerState, provider: "docker_desktop", serviceEpoch: "epoch", previewAvailable: true, frame: undefined,
    };
    let frameEpoch = "old-epoch";
    vi.mocked(api).mockImplementation(async (url) => {
      if (String(url).endsWith("/preview")) {
        return {
          status: "ok", service_epoch: frameEpoch, frame_id: frameEpoch,
          agent_pointer: { scope: 1, desktopEpoch: frameEpoch, events: [{ sequence: 1, kind: "move", points: [{ x: 0.25, y: 0.5 }] }] },
          result: { image: { mime_type: "image/jpeg", data: "AA==" }, width: 800, height: 600 },
        };
      }
      return state;
    });
    render(<ComputerPanel />);
    await screen.findByAltText("Live desktop");
    expect(screen.queryByTestId("agent-pointer")).toBeNull();
    frameEpoch = "epoch";
    await act(async () => useAppStore.setState({runStatus:"idle"}));
    const pointer = await screen.findByTestId("agent-pointer");
    expect(pointer).toHaveStyle({ left: "25%", top: "50%" });
    state = { ...state, lockedBy: "user" };
    await act(async () => useAppStore.setState({runStatus:"running"}));
    expect(screen.queryByTestId("agent-pointer")).toBeNull();
  });

  it("explains an unsupported preview instead of waiting indefinitely", async () => {
    vi.mocked(api).mockResolvedValue({ ...computerState, frame: undefined, previewAvailable: false });
    const { container } = render(<ComputerPanel />);
    expect(await screen.findByText("Live desktop preview is not available")).toBeInTheDocument();
    expect(screen.getByText("Watch the app on your Mac. Agent actions are listed in Activity.")).toBeInTheDocument();
    expect(container.querySelector(".stage-boot-ring")).toBeNull();
    expect(screen.queryByText(/Waiting for .*preview/)).not.toBeInTheDocument();
  });

  it("prefers the current live frame over a transcript thumbnail", async () => {
    useAppStore.setState({
      messages: [
        {
          id: "assistant-1",
          role: "assistant",
          text: "",
          computerFrames: [
            {
              app: "Notes",
              action: "click",
              path: "artifacts/computer/thumbs/action_0001.jpg",
              url: "/api/sessions/session-1/files/artifacts/computer/thumbs/action_0001.jpg?v=1",
            },
          ],
        },
      ],
    });

    render(<ComputerPanel />);

    expect((await screen.findAllByText("Notes · click")).length).toBeGreaterThan(0);
    await waitFor(() => expect(screen.getByAltText("Live desktop")).toHaveAttribute(
      "src",
      "/api/sessions/session-1/files/artifacts/computer/live/user_current.png?v=4",
    ));
  });

  it("shows a running computer tool before its screenshot arrives", async () => {
    useAppStore.setState({
      messages: [
        {
          id: "assistant-1",
          role: "assistant",
          text: "",
          toolCards: [
            {
              id: "tool-1",
              name: "computer_type",
              status: "running",
            },
          ],
        },
      ],
    });

    render(<ComputerPanel />);

    expect((await screen.findAllByText("Notes · type")).length).toBeGreaterThan(0);
  });
  it("falls back to the agent image when the live image fails", async () => {
    useAppStore.setState({ messages: [{ id: "assistant-1", role: "assistant", text: "",
      computerFrames: [{ app: "Notes", url: "/agent.jpg" }] }] });
    render(<ComputerPanel />);
    await waitFor(() => expect(screen.getByAltText("Live desktop")).toHaveAttribute(
      "src", "/api/sessions/session-1/files/artifacts/computer/live/user_current.png?v=4"));
    fireEvent.error(screen.getByAltText("Live desktop"));
    expect(screen.getByAltText("Live desktop")).toHaveAttribute("src", "/agent.jpg");
  });

  it("offers Connect during a run when a disconnected preview fails", async () => {
    vi.mocked(api).mockResolvedValue({ ...computerState, connected: false, agentBound: false,
      frame: undefined, error: "no desktop app is selected" });
    useAppStore.setState({ messages: [{ id: "assistant-1", role: "assistant", text: "",
      computerFrames: [{ app: "Notes", url: "/missing.jpg" }] }] });
    render(<ComputerPanel />);
    await screen.findByText("no desktop app is selected");
    fireEvent.error(screen.getByAltText("Live desktop"));
    expect(screen.queryByAltText("Live desktop")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect" })).toBeEnabled();
  });

  it("shows a disconnected blocker without claiming an app is opening", async () => {
    vi.mocked(api).mockResolvedValue({ sessionId: "session-1", available: true,
      connected: false, error: "no desktop app is selected" });
    render(<ComputerPanel />);
    await screen.findByText("Desktop preview unavailable");
    expect(screen.getByText("no desktop app is selected")).toBeInTheDocument();
    expect(screen.queryByText(/Opening|Connecting/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Connect" })).toBeEnabled();
  });

  it("distinguishes an agent binding waiting for pixels from no app selected", async () => {
    vi.mocked(api).mockResolvedValue({ ...computerState, connected: false,
      frame: undefined, error: "waiting for Notes window" });
    render(<ComputerPanel />);
    await screen.findByText("Waiting for Notes preview");
    expect(screen.queryByText("Desktop preview unavailable")).not.toBeInTheDocument();
    expect(screen.queryByText(/Opening|Connecting/)).not.toBeInTheDocument();
  });

});

it("renders read-only preview frames without requesting a new model observation", async () => {
  useAppStore.setState({sessionId:"session-1",runStatus:"running",messages:[]});
  vi.mocked(api).mockImplementation(async (url) => url.endsWith("/preview")
    ? {status:"ok",result:{image:{mime_type:"image/jpeg",data:"/9j/test"}}}
    : {...computerState,frame:undefined,previewAvailable:true});
  render(<ComputerPanel />);
  expect(await screen.findByAltText("Live desktop")).toHaveAttribute("src","data:image/jpeg;base64,/9j/test");
  expect(vi.mocked(api).mock.calls.some(([url])=>url.endsWith("/computer/preview"))).toBe(true);
  cleanup();
});

it("does not return user control merely because an agent turn starts", async () => {
  useAppStore.setState({sessionId:"session-1",runStatus:"idle",messages:[]});
  vi.mocked(api).mockResolvedValue({...computerState,lockedBy:"user",previewAvailable:false,frame:undefined});
  render(<ComputerPanel />);
  await screen.findByText("You have control on your Mac. Choose Agent to return control.");
  act(()=>useAppStore.setState({runStatus:"running"}));
  await waitFor(()=>expect(screen.getByRole("tab",{name:"You"})).toHaveAttribute("aria-selected","true"));
  expect(vi.mocked(api).mock.calls.some(([url,init])=>url.endsWith("/lease")&&JSON.stringify(init).includes('return'))).toBe(false);
  cleanup();
});

it("prioritizes takeover during an in-flight preview and ignores its stale response", async () => {
  useAppStore.setState({sessionId:"session-1",runStatus:"running",messages:[]});
  let finishFrame!: (value: unknown) => void;
  const pendingFrame=new Promise(resolve=>{finishFrame=resolve});
  vi.mocked(api).mockImplementation(async (url) => {
    if(url.endsWith("/preview"))return pendingFrame;
    if(url.endsWith("/lease"))return {...computerState,lockedBy:"user",frame:undefined,previewAvailable:false};
    return {...computerState,frame:undefined,previewAvailable:true};
  });
  render(<ComputerPanel />);
  await waitFor(()=>expect(vi.mocked(api).mock.calls.some(([url])=>url.endsWith("/preview"))).toBe(true));
  fireEvent.click(screen.getByRole("tab",{name:"You"}));
  await screen.findByText("You have control on your Mac. Choose Agent to return control.");
  await act(async()=>finishFrame({status:"ok",result:{image:{mime_type:"image/jpeg",data:"/9j/stale"}}}));
  expect(screen.getByRole("tab",{name:"You"})).toHaveAttribute("aria-selected","true");
  expect(screen.queryByAltText("Live desktop")).not.toBeInTheDocument();
  cleanup();
});

it("maps scaled manual clicks to the issued frame and suppresses concurrent input", async () => {
  useAppStore.setState({sessionId:"session-1",runStatus:"idle",messages:[]});
  vi.mocked(api).mockClear();
  let finishInput!: (value: unknown) => void;
  const pendingInput=new Promise(resolve=>{finishInput=resolve});
  vi.mocked(api).mockImplementation(async url=>url.endsWith('/preview')
    ? {status:'ok',frame_id:'issued-frame',result:{width:1000,height:500,image:{mime_type:'image/jpeg',data:'/9j/test'}}}
    : url.endsWith('/action') ? pendingInput : {...computerState,runtime:'rust',lockedBy:'user',canControl:true,previewAvailable:true,frame:undefined});
  render(<ComputerPanel/>);
  const img=await screen.findByAltText('Live desktop');
  vi.spyOn(img,'getBoundingClientRect').mockReturnValue({left:10,top:20,width:500,height:250,right:510,bottom:270,x:10,y:20,toJSON:()=>({})});
  Object.defineProperty(img,'naturalWidth',{value:1000});Object.defineProperty(img,'naturalHeight',{value:500});
  fireEvent.click(img,{clientX:260,clientY:145});fireEvent.click(img,{clientX:270,clientY:155});
  await waitFor(()=>expect(vi.mocked(api).mock.calls.filter(([url])=>url.endsWith('/action'))).toHaveLength(1));
  const request=vi.mocked(api).mock.calls.find(([url])=>url.endsWith('/action'))!;
  expect(JSON.parse(String(request[1]?.body))).toMatchObject({action:'click',x:500,y:250,frame_id:'issued-frame',request_id:expect.any(String)});
  await act(async()=>finishInput({status:'ok'}));cleanup();
});

it("rejects letterbox clicks and preserves text when manual input is refused", async () => {
  vi.mocked(api).mockClear();
  useAppStore.setState({sessionId:"session-1",runStatus:"idle",messages:[]});
  vi.mocked(api).mockImplementation(async url=>{
    if(url.endsWith('/preview'))return {status:'ok',frame_id:'issued-frame',result:{width:1000,height:500,image:{mime_type:'image/jpeg',data:'/9j/test'}}};
    if(url.endsWith('/action'))throw new Error('Displayed frame expired; no input sent');
    return {...computerState,runtime:'rust',lockedBy:'user',canControl:true,previewAvailable:true,frame:undefined};
  });
  render(<ComputerPanel/>);const img=await screen.findByAltText('Live desktop');
  vi.spyOn(img,'getBoundingClientRect').mockReturnValue({left:0,top:0,width:500,height:500,right:500,bottom:500,x:0,y:0,toJSON:()=>({})});
  Object.defineProperty(img,'naturalWidth',{value:1000});Object.defineProperty(img,'naturalHeight',{value:500});
  fireEvent.click(img,{clientX:200,clientY:20});
  expect(vi.mocked(api).mock.calls.some(([url])=>url.endsWith('/action'))).toBe(false);
  const field=screen.getByPlaceholderText('Type into the app…');fireEvent.change(field,{target:{value:'Keep this draft'}});fireEvent.keyDown(field,{key:'Enter'});
  expect(await screen.findByRole('alert')).toHaveTextContent('Displayed frame expired');expect(field).toHaveValue('Keep this draft');cleanup();
});

it("renders screen_locked interruption banner and agent cursor overlay", async () => {
  vi.mocked(api).mockResolvedValue({
    ...computerState,
    runtime: "rust",
    interruptionReason: "screen_locked",
    lastActionBounds: {
      method: "click",
      x: 100,
      y: 80,
      width: 40,
      height: 20,
      window_bounds: { x: 0, y: 0, width: 800, height: 600 },
    },
  });
  render(<ComputerPanel />);
  expect(
    await screen.findByText("Paused because your Mac screen is locked. Unlock your Mac, then return control."),
  ).toBeInTheDocument();
  expect(screen.getByTestId("agent-cursor-overlay")).toHaveStyle({
    left: "12.5%",
    top: "13.333333333333334%",
  });
  cleanup();
});

it("streams live JPEG frames over EventSource when available", async () => {
  const listeners: Record<string, ((event: MessageEvent) => void)[]> = {};
  const close = vi.fn();
  class MockEventSource {
    url: string;
    onerror: (() => void) | null = null;
    constructor(url: string) {
      this.url = url;
    }
    addEventListener(name: string, fn: (event: MessageEvent) => void) {
      listeners[name] = listeners[name] || [];
      listeners[name].push(fn);
    }
    removeEventListener() {}
    close = close;
  }
  vi.stubGlobal("EventSource", MockEventSource);
  vi.mocked(api).mockResolvedValue({
    ...computerState,
    runtime: "rust",
    previewAvailable: true,
    frame: undefined,
  });
  try {
    render(<ComputerPanel />);
    await waitFor(() => expect(listeners.frame?.length).toBeGreaterThan(0));
    act(() => {
      listeners.frame[0]({
        data: JSON.stringify({
          status: "ok",
          frame_id: "sse-1",
          result: { width: 640, height: 480, image: { mime_type: "image/jpeg", data: "/9j/stream" } },
        }),
      } as MessageEvent);
    });
    expect(await screen.findByAltText("Live desktop")).toHaveAttribute(
      "src",
      "data:image/jpeg;base64,/9j/stream",
    );
  } finally {
    vi.unstubAllGlobals();
    cleanup();
  }
});

it("sends count=2 when double-clicking the live desktop preview", async () => {
  vi.mocked(api).mockClear();
  useAppStore.setState({ sessionId: "session-1", runStatus: "idle", messages: [] });
  vi.mocked(api).mockImplementation(async (url) =>
    url.endsWith("/preview")
      ? { status: "ok", frame_id: "issued-frame", result: { width: 1000, height: 500, image: { mime_type: "image/jpeg", data: "/9j/test" } } }
      : { ...computerState, runtime: "rust", lockedBy: "user", canControl: true, previewAvailable: true, frame: undefined },
  );
  render(<ComputerPanel />);
  const img = await screen.findByAltText("Live desktop");
  vi.spyOn(img, "getBoundingClientRect").mockReturnValue({
    left: 0,
    top: 0,
    width: 500,
    height: 250,
    right: 500,
    bottom: 250,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  });
  Object.defineProperty(img, "naturalWidth", { value: 1000 });
  Object.defineProperty(img, "naturalHeight", { value: 500 });
  fireEvent.doubleClick(img, { clientX: 250, clientY: 125 });
  await waitFor(() =>
    expect(vi.mocked(api).mock.calls.filter(([url]) => url.endsWith("/action"))).toHaveLength(1),
  );
  const req = vi.mocked(api).mock.calls.find(([url]) => url.endsWith("/action"))!;
  expect(JSON.parse(String(req[1]?.body))).toMatchObject({
    action: "click",
    x: 500,
    y: 250,
    count: 2,
    frame_id: "issued-frame",
  });
  cleanup();
});

it("forwards printable key presses from the focused live desktop preview", async () => {
  vi.mocked(api).mockClear();
  useAppStore.setState({ sessionId: "session-1", runStatus: "idle", messages: [] });
  vi.mocked(api).mockImplementation(async (url) =>
    url.endsWith("/preview")
      ? { status: "ok", frame_id: "issued-frame", result: { width: 1000, height: 500, image: { mime_type: "image/jpeg", data: "/9j/test" } } }
      : { ...computerState, runtime: "rust", lockedBy: "user", canControl: true, previewAvailable: true, frame: undefined },
  );
  render(<ComputerPanel />);
  const img = await screen.findByAltText("Live desktop");
  fireEvent.keyDown(img, { key: "k" });
  await waitFor(() =>
    expect(vi.mocked(api).mock.calls.filter(([url]) => url.endsWith("/action"))).toHaveLength(1),
  );
  const req = vi.mocked(api).mock.calls.find(([url]) => url.endsWith("/action"))!;
  expect(JSON.parse(String(req[1]?.body))).toMatchObject({
    action: "type",
    text: "k",
    frame_id: "issued-frame",
  });
  cleanup();
});

it("renders permission onboarding deep-links and SkyLens loupe over lastActionBounds", async () => {
  vi.mocked(api).mockImplementation(async (url) => {
    if (url.endsWith("/permission")) return { ok: true, accessibility: true, screen_recording: true };
    return {
      ...computerState,
      runtime: "rust",
      connected: false,
      frame: undefined,
      permissions: { accessibility: false, screen_recording: false, input_monitoring: true },
    };
  });
  render(<ComputerPanel />);
  const onboarding = await screen.findByTestId("permission-onboarding");
  expect(onboarding).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Enable Accessibility" }));
  await waitFor(() =>
    expect(vi.mocked(api).mock.calls.some(
      ([url, init]) => url.endsWith("/permission") && JSON.parse(String(init?.body)).open_settings === true && JSON.parse(String(init?.body)).kind === "accessibility",
    )).toBe(true),
  );
  cleanup();

  vi.mocked(api).mockResolvedValue({
    ...computerState,
    runtime: "rust",
    lastActionBounds: {
      method: "click",
      x: 120,
      y: 90,
      width: 40,
      height: 20,
      window_bounds: { x: 0, y: 0, width: 800, height: 600 },
    },
  });
  render(<ComputerPanel />);
  expect(await screen.findByTestId("agent-lens-loupe")).toHaveTextContent("click (120, 90)");
  cleanup();
});

it("streams H.264 frames via WebSocket and WebCodecs VideoDecoder and falls back to SSE cleanly", async () => {
  const wsInstances: MockWebSocket[] = [];
  class MockWebSocket {
    binaryType = "blob";
    onmessage: ((ev: { data: unknown }) => void) | null = null;
    onerror: (() => void) | null = null;
    onclose: (() => void) | null = null;
    close = vi.fn();
    constructor() { wsInstances.push(this); }
  }
  const streams: MockEventSource[] = [];
  class MockEventSource extends EventTarget {
    close = vi.fn();
    readonly url: string;
    constructor(url: string) { super(); this.url = url; streams.push(this); }
  }
  const configured: unknown[] = [];
  class MockVideoDecoder {
    state = "configured";
    output: (frame: { displayWidth: number; displayHeight: number; close: () => void }) => void;
    constructor(init: { output: (frame: { displayWidth: number; displayHeight: number; close: () => void }) => void }) {
      this.output = init.output;
    }
    configure(cfg: unknown) { configured.push(cfg); }
    decode() {
      this.output({ displayWidth: 640, displayHeight: 360, close: vi.fn() });
    }
    close() { this.state = "closed"; }
  }
  class MockChunk {
    init: unknown;
    constructor(init: unknown) { this.init = init; }
  }
  vi.stubGlobal("WebSocket", MockWebSocket);
  vi.stubGlobal("VideoDecoder", MockVideoDecoder);
  vi.stubGlobal("EncodedVideoChunk", MockChunk);
  vi.stubGlobal("EventSource", MockEventSource);
  vi.mocked(api).mockResolvedValue({ ...computerState, runtime: "rust", previewAvailable: true, frame: undefined });
  try {
    render(<ComputerPanel />);
    await waitFor(() => expect(wsInstances).toHaveLength(1));
    // Build minimal v1 binary H264 keyframe packet with codec='avc1.42E01F', avcc=[1,2,3], sample=[4,5]
    const codec = new TextEncoder().encode("avc1.42E01F");
    const buf = new ArrayBuffer(29 + codec.length + 3 + 2);
    const dv = new DataView(buf);
    dv.setUint8(0, 1);
    dv.setUint8(1, 0x03);
    dv.setUint32(6, 1);
    dv.setUint16(10, 640);
    dv.setUint16(12, 360);
    dv.setFloat64(14, 100);
    dv.setUint8(22, codec.length);
    dv.setUint16(23, 3);
    dv.setUint32(25, 2);
    new Uint8Array(buf, 29, codec.length).set(codec);
    act(() => {
      wsInstances[0].onmessage?.({ data: buf });
    });
    expect(await screen.findByTestId("live-desktop-canvas")).toBeVisible();
    expect(configured).toHaveLength(1);
    expect(screen.getByTestId("stream-telemetry-badge")).toHaveTextContent("H.264");
    expect(streams).toHaveLength(0);

    act(() => wsInstances[0].onclose?.());
    await waitFor(() => expect(streams).toHaveLength(1));
    expect(streams[0].url).toBe("/api/sessions/session-1/computer/stream");
    expect(screen.getByTestId("live-desktop-canvas")).not.toBeVisible();
    act(() => {
      streams[0].dispatchEvent(new MessageEvent("frame", { data: JSON.stringify({
        status: "ok", frame_id: "fallback-frame",
        result: { width: 640, height: 360, image: { mime_type: "image/jpeg", data: "AA==" } },
      }) }));
    });
    expect(await screen.findByAltText("Live desktop")).toHaveAttribute("src", "data:image/jpeg;base64,AA==");
    expect(screen.getByTestId("stream-telemetry-badge")).toHaveTextContent("SSE · JPEG");
  } finally {
    vi.unstubAllGlobals();
    cleanup();
  }
});

it("shows streamed agent pointer actions only on the matching window and hides on takeover", async () => {
  class PreviewEvents extends EventTarget {
    constructor() { super(); stream = this; }
    close() {}
  }
  let stream: PreviewEvents;
  vi.mocked(api).mockClear();
  vi.stubGlobal("EventSource", PreviewEvents);
  vi.stubGlobal("VideoDecoder", undefined);
  const state: ComputerState = { ...computerState, runtime: "rust", previewAvailable: true, frame: undefined };
  vi.mocked(api).mockImplementation(async (path) => {
    if (String(path).endsWith("/preview")) return { status: "error" };
    return state;
  });
  useAppStore.setState({ sessionId: "session-1", runStatus: "running", computerPanelMode: "expanded", messages: [] });
  try {
    render(<ComputerPanel />);
    await waitFor(() => expect(stream).toBeDefined());
    act(() => stream.dispatchEvent(new MessageEvent("frame", { data: JSON.stringify({
      status: "ok", frame_id: "frame-1", state,
      result: { pid: 12, window_id: 43, width: 800, height: 600, image: { mime_type: "image/jpeg", data: "AA==" } },
    }) })));
    const send = (next: ComputerState) => act(() => {
      stream.dispatchEvent(new MessageEvent("status", { data: JSON.stringify(next) }));
    });
    const trace: NonNullable<ComputerState["agentPointer"]> = { scope: 1, pid: 12, windowId: 43, events: [
      { sequence: 1, kind: "move", points: [{ x: 0.2, y: 0.3 }] },
      { sequence: 2, kind: "click", points: [{ x: 0.4, y: 0.5 }] },
      { sequence: 3, kind: "drag", points: [{ x: 0.4, y: 0.5 }, { x: 0.6, y: 0.2 }, { x: 0.8, y: 0.7 }] },
    ] };
    send({ ...state, agentPointer: { ...trace, windowId: 99 } });
    expect(screen.queryByTestId("agent-pointer")).toBeNull();
    send({ ...state, agentPointer: trace });
    const pointer = await screen.findByTestId("agent-pointer");
    await waitFor(() => expect(pointer).toHaveStyle({ left: "80%", top: "70%" }));
    expect(pointer).toHaveAttribute("data-action", "drag");
    expect(vi.mocked(api).mock.calls.some(([url, init]) => String(url).endsWith("/action") && init?.method === "POST")).toBe(false);
    send({ ...state, lockedBy: "user", agentPointer: trace });
    expect(screen.queryByTestId("agent-pointer")).toBeNull();
  } finally {
    cleanup();
    vi.unstubAllGlobals();
  }
});

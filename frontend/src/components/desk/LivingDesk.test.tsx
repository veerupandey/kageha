import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { LivingDesk } from "./LivingDesk";
import { useAppStore } from "../../store/appStore";
import { jsonResponse } from "../../testHelpers";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useAppStore.setState({ workInbox: { attention: [], recent: [], surfaces: [] } });
});

const makeSurface = (overrides: Record<string, unknown>) => ({
  workspaceId: "default", origin: { sessionId: "s1", turnId: "t1" }, revision: 1, branchId: "main",
  actions: [], evidence: [], updatedAt: 100, ...overrides,
});

describe("LivingDesk", () => {
  it("stays completely calm when there are no pending surfaces or attention items", () => {
    useAppStore.setState({ workInbox: { attention: [], recent: [], surfaces: [] } });
    const { container } = render(<LivingDesk />);
    expect(container.firstChild).toBeNull();
  });

  it("renders prepared Work Surfaces, opens interactive SurfaceBoard, and dispatches bound actions with unique request_id", async () => {
    const surfaceV1 = makeSurface({
      id: "surf-mail-1", state: "awaiting_review", title: "Email to alex@example.com", subtitle: "Friday slot · via work@company.com",
      board: {
        version: 1, layout: { mode: "stack", density: "compact" },
        blocks: [
          { id: "summary", type: "callout", title: "Friday slot", subtitle: "From work@company.com → To alex@example.com", data: { text: "Staged for review." } },
          { id: "decision", type: "actions", data: { buttons: [{ id: "send_email", label: "Approve & send", style: "primary" }] } },
        ],
      },
      actions: [{ id: "send_email", blockId: "decision", blockRevision: 1, label: "Approve & send", kind: "operation", operationRef: "gmail.send:gmail:mail-1", review: "required" }],
      evidence: [{ kind: "source", ref: "gmail-outbox:mail-1", accountId: "gmail" }],
    });
    const surfaceV2 = {
      ...surfaceV1, revision: 2, state: "completed",
      board: { version: 2, layout: { mode: "stack", density: "compact" }, blocks: [{ id: "summary", type: "callout", title: "Friday slot", data: { text: "Delivered via Gmail (msg-99)." } }] },
      evidence: [...surfaceV1.evidence, { kind: "receipt", ref: "gmail-message:msg-99", accountId: "gmail" }],
    };

    const actionPayloads: Array<Record<string, unknown>> = [];
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/api/surfaces/surf-mail-1" && (!init?.method || init.method === "GET")) return jsonResponse(surfaceV1);
      if (url === "/api/surfaces/surf-mail-1/actions" && init?.method === "POST") {
        actionPayloads.push(JSON.parse(String(init.body)) as Record<string, unknown>);
        return jsonResponse({ ok: true, state: "completed", surface: surfaceV2 });
      }
      if (url === "/api/surfaces/surf-mail-1/project" && init?.method === "POST") {
        return jsonResponse({ ok: true, projectionId: "surf-proj-surf-mail-1", surfaceId: "surf-mail-1", revision: 1 });
      }
      if (url === "/api/work-inbox") return jsonResponse({ attention: [], results: [], surfaces: [] });
      return jsonResponse({});
    }));

    useAppStore.setState({
      workInbox: {
        attention: [], results: [{ id: "r1", title: "Morning report", delivery: "sent" }],
        surfaces: [{ id: "surf-mail-1", revision: 1, state: "awaiting_review", title: "Email to alex@example.com", subtitle: "Friday slot · via work@company.com", actionCount: 1, evidenceCount: 1 }],
      },
    });

    render(<LivingDesk />);
    expect(screen.getByText("Email to alex@example.com")).toBeTruthy();
    expect(screen.getByText("1 handled recently")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Email to alex@example.com/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Pin to desktop" }));
    await screen.findByText("Pinned");

    fireEvent.click(await screen.findByRole("button", { name: "Approve & send" }));
    await screen.findByText("Delivered via Gmail (msg-99).");
    expect(screen.getByText(/gmail-message:msg-99/)).toBeTruthy();
    await waitFor(() => expect(actionPayloads).toHaveLength(1));
    expect(actionPayloads[0]).toMatchObject({ revision: 1, block_id: "decision", action_id: "send_email" });
    expect(typeof actionPayloads[0].request_id).toBe("string");
  });

  it("launches and unpins Persistent Personal Apps on the Living Desk", async () => {
    const appSurface = makeSurface({
      id: "app-q4", origin: { sessionId: "s1" }, state: "pinned_app", title: "Weekly Budget Tracker", subtitle: "Personal app · 1 block",
      board: { version: 1, blocks: [{ id: "m1", type: "markdown", data: { text: "Budget is on track." } }] },
      evidence: [{ kind: "source", ref: "canvas:s1@v1" }], updatedAt: 200,
    });
    const deleted: string[] = [], refreshed: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/api/surfaces/app-q4/refresh" && init?.method === "POST") { refreshed.push(url); return jsonResponse({ ok: true, surface: appSurface }); }
      if (url === "/api/surfaces/app-q4" && init?.method === "DELETE") { deleted.push(url); return jsonResponse({ ok: true, id: "app-q4", state: "archived" }); }
      if (url === "/api/surfaces/app-q4") return jsonResponse(appSurface);
      return jsonResponse({ attention: [], results: [], surfaces: [] });
    }));

    useAppStore.setState({
      workInbox: { attention: [], results: [], surfaces: [{ id: "app-q4", revision: 1, state: "pinned_app", title: "Weekly Budget Tracker", subtitle: "Personal app · 1 block" }] },
    });

    render(<LivingDesk />);
    expect(screen.getByText("Your Personal Apps")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /Weekly Budget Tracker/ }));
    await screen.findByText("Budget is on track.");
    fireEvent.click(screen.getByRole("button", { name: "Refresh with Kageha" }));
    await waitFor(() => expect(refreshed).toEqual(["/api/surfaces/app-q4/refresh"]));
    fireEvent.click(screen.getByRole("button", { name: "Remove app" }));
    await waitFor(() => expect(deleted).toEqual(["/api/surfaces/app-q4"]));
  });

  it("executes zero-LLM instant actions and resolves live bindings on pinned personal apps", async () => {
    const appSurface = makeSurface({
      id: "app-live",
      origin: { sessionId: "s1" },
      state: "pinned_app",
      title: "Ops Counter",
      subtitle: "Personal app · 1 block",
      board: {
        version: 1,
        blocks: [{
          id: "ops",
          type: "html",
          title: "Ops",
          data: {
            html: "<div>Ops</div>",
            bindings: [{ key: "metrics", kind: "file", path: "outputs/metrics.json" }],
            actions: [{ id: "bump_now", label: "Bump", style: "primary", kind: "local_script" }],
          },
        }],
      },
      actions: [{ id: "bump_now", label: "Bump", kind: "local_script", operationRef: "app.local_script:scripts/bump.sh" }],
      evidence: [],
      updatedAt: 300,
    });
    const bindingCalls: string[] = [];
    const actionCalls: Array<Record<string, unknown>> = [];
    const inboxCalls: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/api/surfaces/app-live") return jsonResponse(appSurface);
      if (url.startsWith("/api/surfaces/app-live/bindings")) {
        bindingCalls.push(url);
        return jsonResponse({ ok: true, data: { metrics: { count: 1 } } });
      }
      if (url === "/api/surfaces/app-live/actions" && init?.method === "POST") {
        actionCalls.push(JSON.parse(String(init.body)) as Record<string, unknown>);
        return jsonResponse({
          ok: true, instant: true, elapsed_ms: 8, state: "completed",
          data: { count: 2 }, app_state: { done: true },
          bindings: { data: { metrics: { count: 2 } }, errors: {} },
        });
      }
      if (url.includes("/api/work-inbox")) inboxCalls.push(url);
      return jsonResponse({ attention: [], results: [], surfaces: [] });
    }));

    useAppStore.setState({
      workInbox: { attention: [], results: [], surfaces: [{ id: "app-live", revision: 1, state: "pinned_app", title: "Ops Counter", subtitle: "Personal app · 1 block" }] },
    });

    render(<LivingDesk />);
    fireEvent.click(screen.getByRole("button", { name: /Ops Counter/ }));
    const bumpBtn = await screen.findByRole("button", { name: "Bump" });
    fireEvent.click(bumpBtn);
    await screen.findByText("Instant · 8ms");
    expect(actionCalls).toHaveLength(1);
    expect(actionCalls[0]).toMatchObject({ revision: 1, block_id: "ops", action_id: "bump_now", compact: true });
    expect(inboxCalls).toHaveLength(0);
    expect(bindingCalls.length).toBeLessThanOrEqual(1);
  });

  it("manages zero-cost Event Reflexes on pinned apps with read-only local_script probes", async () => {
    const appSurface = makeSurface({
      id: "app-reflex", origin: { sessionId: "s1" }, state: "pinned_app", title: "Server Watch", subtitle: "Personal app · 1 block",
      board: { version: 1, blocks: [{ id: "ops", type: "markdown", data: { text: "All services nominal." } }] },
      actions: [{ id: "check_now", blockId: "ops", label: "Check Health", kind: "local_script", script: "scripts/check.sh", readOnly: true, operationRef: "app.local_script:scripts/check.sh" }],
      updatedAt: 400,
    });
    let triggers: Array<Record<string, unknown>> = [];
    const created: Array<Record<string, unknown>> = [];
    const toggled: Array<{ id: string; enabled: boolean }> = [];
    const deleted: string[] = [];

    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/api/surfaces/app-reflex") return jsonResponse(appSurface);
      if (url === "/api/triggers?surface_id=app-reflex") return jsonResponse({ ok: true, items: triggers });
      if (url === "/api/triggers" && init?.method === "POST") {
        const b = JSON.parse(String(init.body)) as Record<string, unknown>;
        created.push(b);
        triggers = [{ id: "trig-1", name: b.name, kind: "app_alert", target: "app-reflex", instruction: b.instruction, origin_session: "s1", cooldown_secs: b.cooldown_secs, enabled: true, fire_count: 1, created_at: 400, reflex: { block_id: b.block_id, action_id: b.action_id, cadence_secs: b.cadence_secs, condition_state: "clear", consecutive_failures: 0, last_session_id: "sess-outcome-1", last_outcome: "completed", notify: b.notify, next_check_at: 700 } }];
        return jsonResponse({ ok: true, id: "trig-1" });
      }
      if (url === "/api/triggers/trig-1/toggle" && init?.method === "POST") {
        const { enabled } = JSON.parse(String(init.body)) as { enabled: boolean };
        toggled.push({ id: "trig-1", enabled });
        triggers = triggers.map((t) => ({ ...t, enabled }));
        return jsonResponse({ ok: true, id: "trig-1", enabled });
      }
      if (url === "/api/triggers/trig-1" && init?.method === "DELETE") { deleted.push("trig-1"); triggers = []; return jsonResponse({ ok: true, id: "trig-1" }); }
      return jsonResponse({ attention: [], results: [], surfaces: [] });
    }));

    useAppStore.setState({ workInbox: { attention: [], results: [], surfaces: [{ id: "app-reflex", revision: 1, state: "pinned_app", title: "Server Watch", subtitle: "Personal app · 1 block" }] } });
    render(<LivingDesk />);
    fireEvent.click(screen.getByRole("button", { name: /Server Watch/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Event reflexes" }));
    expect(await screen.findByText("$0 LLM while quiet · wakes on alert")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Reflex instruction"), { target: { value: "Restart worker and summarize root cause." } });
    fireEvent.click(screen.getByRole("button", { name: "Add reflex" }));
    await screen.findByText("Watching");
    expect(created[0]).toMatchObject({ kind: "app_alert", target: "app-reflex", block_id: "ops", action_id: "check_now", cadence_secs: 300, cooldown_secs: 300, notify: ["inbox"] });
    fireEvent.click(screen.getByRole("button", { name: /Pause Server Watch/ }));
    await screen.findByText("Paused");
    expect(toggled).toEqual([{ id: "trig-1", enabled: false }]);
    fireEvent.click(screen.getByRole("button", { name: /Delete Server Watch/ }));
    await waitFor(() => expect(deleted).toEqual(["trig-1"]));
  });
});

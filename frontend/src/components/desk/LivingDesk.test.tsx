import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { LivingDesk } from "./LivingDesk";
import { useAppStore } from "../../store/appStore";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useAppStore.setState({ workInbox: { attention: [], recent: [], surfaces: [] } });
});

describe("LivingDesk", () => {
  it("stays completely calm when there are no pending surfaces or attention items", () => {
    useAppStore.setState({ workInbox: { attention: [], recent: [], surfaces: [] } });
    const { container } = render(<LivingDesk />);
    expect(container.firstChild).toBeNull();
  });

  it("renders prepared Work Surfaces, opens interactive SurfaceBoard, and dispatches bound actions with unique request_id", async () => {
    const surfaceV1 = {
      id: "surf-mail-1",
      workspaceId: "default",
      origin: { sessionId: "s1", turnId: "t1" },
      revision: 1,
      branchId: "main",
      state: "awaiting_review",
      title: "Email to alex@example.com",
      subtitle: "Friday slot · via work@company.com",
      board: {
        version: 1,
        layout: { mode: "stack", density: "compact" },
        blocks: [
          { id: "summary", type: "callout", title: "Friday slot", subtitle: "From work@company.com → To alex@example.com", data: { text: "Staged for review." } },
          { id: "decision", type: "actions", data: { buttons: [{ id: "send_email", label: "Approve & send", style: "primary" }] } },
        ],
      },
      actions: [{ id: "send_email", blockId: "decision", blockRevision: 1, label: "Approve & send", kind: "operation", operationRef: "gmail.send:gmail:mail-1", review: "required" }],
      evidence: [{ kind: "source", ref: "gmail-outbox:mail-1", accountId: "gmail" }],
      updatedAt: 100,
    };
    const surfaceV2 = {
      ...surfaceV1,
      revision: 2,
      state: "completed",
      board: {
        version: 2,
        layout: { mode: "stack", density: "compact" },
        blocks: [{ id: "summary", type: "callout", title: "Friday slot", data: { text: "Delivered via Gmail (msg-99)." } }],
      },
      evidence: [...surfaceV1.evidence, { kind: "receipt", ref: "gmail-message:msg-99", accountId: "gmail" }],
    };

    const actionPayloads: Array<Record<string, unknown>> = [];
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/api/surfaces/surf-mail-1" && (!init?.method || init.method === "GET")) {
        return new Response(JSON.stringify(surfaceV1), { headers: { "content-type": "application/json" } });
      }
      if (url === "/api/surfaces/surf-mail-1/actions" && init?.method === "POST") {
        actionPayloads.push(JSON.parse(String(init.body)) as Record<string, unknown>);
        return new Response(JSON.stringify({ ok: true, state: "completed", surface: surfaceV2 }), { headers: { "content-type": "application/json" } });
      }
      if (url === "/api/surfaces/surf-mail-1/project" && init?.method === "POST") {
        return new Response(JSON.stringify({ ok: true, projectionId: "surf-proj-surf-mail-1", surfaceId: "surf-mail-1", revision: 1 }), { headers: { "content-type": "application/json" } });
      }
      if (url === "/api/work-inbox") {
        return new Response(JSON.stringify({ attention: [], results: [], surfaces: [] }), { headers: { "content-type": "application/json" } });
      }
      return new Response(JSON.stringify({}), { headers: { "content-type": "application/json" } });
    }));

    useAppStore.setState({
      workInbox: {
        attention: [],
        results: [{ id: "r1", title: "Morning report", delivery: "sent" }],
        surfaces: [{
          id: "surf-mail-1",
          revision: 1,
          state: "awaiting_review",
          title: "Email to alex@example.com",
          subtitle: "Friday slot · via work@company.com",
          actionCount: 1,
          evidenceCount: 1,
        }],
      },
    });

    render(<LivingDesk />);
    expect(screen.getByText("Email to alex@example.com")).toBeTruthy();
    expect(screen.getByText("1 handled recently")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Email to alex@example.com/ }));
    const pinBtn = await screen.findByRole("button", { name: "Pin to desktop" });
    fireEvent.click(pinBtn);
    await screen.findByText("Pinned");

    const approveBtn = await screen.findByRole("button", { name: "Approve & send" });
    fireEvent.click(approveBtn);

    await screen.findByText("Delivered via Gmail (msg-99).");
    expect(screen.getByText(/gmail-message:msg-99/)).toBeTruthy();
    await waitFor(() => expect(actionPayloads).toHaveLength(1));
    expect(actionPayloads[0]).toMatchObject({ revision: 1, block_id: "decision", action_id: "send_email" });
    expect(typeof actionPayloads[0].request_id).toBe("string");
  });

  it("launches and unpins Persistent Personal Apps on the Living Desk", async () => {
    const appSurface = {
      id: "app-q4",
      workspaceId: "default",
      origin: { sessionId: "s1" },
      revision: 1,
      branchId: "main",
      state: "pinned_app",
      title: "Weekly Budget Tracker",
      subtitle: "Personal app · 1 block",
      board: { version: 1, blocks: [{ id: "m1", type: "markdown", data: { text: "Budget is on track." } }] },
      actions: [],
      evidence: [{ kind: "source", ref: "canvas:s1@v1" }],
      updatedAt: 200,
    };
    const deleted: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url === "/api/surfaces/app-q4" && init?.method === "DELETE") {
        deleted.push(url);
        return new Response(JSON.stringify({ ok: true, id: "app-q4", state: "archived" }), { headers: { "content-type": "application/json" } });
      }
      if (url === "/api/surfaces/app-q4") {
        return new Response(JSON.stringify(appSurface), { headers: { "content-type": "application/json" } });
      }
      return new Response(JSON.stringify({ attention: [], results: [], surfaces: [] }), { headers: { "content-type": "application/json" } });
    }));

    useAppStore.setState({
      workInbox: {
        attention: [],
        results: [],
        surfaces: [{ id: "app-q4", revision: 1, state: "pinned_app", title: "Weekly Budget Tracker", subtitle: "Personal app · 1 block" }],
      },
    });

    render(<LivingDesk />);
    expect(screen.getByText("Your Personal Apps")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /Weekly Budget Tracker/ }));
    await screen.findByText("Budget is on track.");
    fireEvent.click(screen.getByRole("button", { name: "Remove app" }));
    await waitFor(() => expect(deleted).toEqual(["/api/surfaces/app-q4"]));
  });
});

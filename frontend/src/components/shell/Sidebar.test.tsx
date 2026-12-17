import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { CommandPalette } from "./CommandPalette";
import { Sidebar } from "./Sidebar";
import { useAppStore } from "../../store/appStore";
import type { SessionRun, SessionSummary } from "../../lib/types";

const INITIAL_STATE = useAppStore.getState();

function makeSession(overrides: Partial<SessionSummary> & { session_id: string }): SessionSummary {
  return {
    title: "Untitled thread",
    updated_at: Math.floor(Date.now() / 1000),
    pinned: false,
    archived: false,
    ...overrides,
  };
}

function makeRun(sessionId: string, overrides: Partial<SessionRun> = {}): SessionRun {
  return {
    sessionId,
    status: "idle",
    turnId: null,
    cursor: 0,
    liveText: "",
    liveThinking: "",
    activityLabel: null,
    tools: {},
    toolOrder: [],
    workers: [],
    taskPlan: null,
    pendingApproval: null,
    browserHandoff: null,
    error: null,
    ...overrides,
  };
}

function seedStore(patch: Record<string, unknown>) {
  useAppStore.setState({
    sessionsById: {},
    sessionOrder: [],
    runsById: {},
    activeSessionId: null,
    searchQuery: "",
    activeView: null,
    theme: "dark",
    agents: [],
    meta: { brand: "Kageha", runtime: "rust", project_root: "/Users/dev/kageha_rust", features: {} },
    notifications: [],
    workInbox: { attention: [], recent: [] },
    sessionsNextOffset: null,
    loadingMoreSessions: false,
    ...patch,
  } as Partial<ReturnType<typeof useAppStore.getState>>);
}

describe("Sidebar", () => {
  beforeEach(() => {
    vi.useRealTimers();
    seedStore({});
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    useAppStore.setState(INITIAL_STATE, true);
  });

  it("uses first user snippets for New thread and preserves full titles on hover", () => {
    const full = "Inspect the shared repository and review the release for Vancouver";
    seedStore({ sessionOrder: ["summary", "cached", "empty"], sessionsById: {
      summary: { ...makeSession({ session_id: "summary", title: "New thread" }), first_user_message: full },
      cached: makeSession({ session_id: "cached", title: "New thread" }),
      empty: makeSession({ session_id: "empty", title: "New thread" }),
    }, detailsById: { cached: { messages: [{ role: "assistant", text: "Hello" }, { role: "user", text: "Inspect the shared repository and review the release for Toronto" }] } } });
    render(<Sidebar />);
    expect(screen.getByRole("button", { name: full }).title).toContain("Vancouver");
    expect(screen.queryByRole("button", { name: /release for Toronto/ })).toBeNull();
    expect(within(screen.getByRole("navigation", { name: "Threads" })).getAllByRole("button", { name: /^New thread$/ })).toHaveLength(2);
    fireEvent.change(screen.getByRole("textbox", { name: "Filter threads" }), { target: { value: "Vancouver" } });
    expect(screen.getByRole("button", { name: full })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /release for Toronto/ })).toBeNull();
  });

  it("groups threads by local calendar midnight boundaries (yesterday 11pm is Yesterday, not Today)", () => {
    vi.useFakeTimers();
    // Local time: 2026-05-10 00:30:00 (only 1.5h after yesterday 23:00!)
    vi.setSystemTime(new Date(2026, 4, 10, 0, 30, 0));

    const pinnedTs = Math.floor(new Date(2026, 4, 1, 10, 0, 0).getTime() / 1000);
    const todayTs = Math.floor(new Date(2026, 4, 10, 0, 15, 0).getTime() / 1000);
    const yesterdayLateTs = Math.floor(new Date(2026, 4, 9, 23, 0, 0).getTime() / 1000);
    const pastWeekTs = Math.floor(new Date(2026, 4, 6, 14, 0, 0).getTime() / 1000);
    const earlierTs = Math.floor(new Date(2026, 3, 20, 9, 0, 0).getTime() / 1000);

    seedStore({
      sessionOrder: ["s-pin", "s-today", "s-yest", "s-week", "s-old"],
      sessionsById: {
        "s-pin": makeSession({ session_id: "s-pin", title: "Pinned roadmap", pinned: true, updated_at: pinnedTs }),
        "s-today": makeSession({ session_id: "s-today", title: "Midnight fix", updated_at: todayTs }),
        "s-yest": makeSession({ session_id: "s-yest", title: "Late night PR", updated_at: yesterdayLateTs }),
        "s-week": makeSession({ session_id: "s-week", title: "Midweek audit", updated_at: pastWeekTs }),
        "s-old": makeSession({ session_id: "s-old", title: "April kickoff", updated_at: earlierTs }),
      },
    });

    render(<Sidebar />);
    const nav = screen.getByRole("navigation", { name: "Threads" });

    const groupOf = (threadTitle: string) => {
      const btn = within(nav).getByRole("button", { name: new RegExp(threadTitle) });
      // Group container is the ancestor holding the sticky header
      const section = btn.closest("div.mb-3, div.mb-2\\.5") as HTMLElement;
      return section?.querySelector("span")?.textContent;
    };

    expect(groupOf("Pinned roadmap")).toBe("Pinned");
    expect(groupOf("Midnight fix")).toBe("Today");
    expect(groupOf("Late night PR")).toBe("Yesterday");
    expect(groupOf("Midweek audit")).toBe("Past 7 days");
    expect(groupOf("April kickoff")).toBe("Earlier");
  });

  it("supports keyboard navigation (ArrowDown + Enter) and cross-tab Archived empty-state hint + Clear filter", () => {
    const openSession = vi.fn().mockResolvedValue(undefined);
    const nowSec = Math.floor(Date.now() / 1000);

    seedStore({
      openSession,
      sessionOrder: ["s1", "s2", "s-arch"],
      sessionsById: {
        s1: makeSession({ session_id: "s1", title: "Alpha build", updated_at: nowSec }),
        s2: makeSession({ session_id: "s2", title: "Beta deploy", updated_at: nowSec - 60 }),
        "s-arch": makeSession({ session_id: "s-arch", title: "Legacy billing migration", archived: true, updated_at: nowSec - 120 }),
      },
    });

    render(<Sidebar />);
    const input = screen.getByRole("textbox", { name: "Filter threads" });

    // ArrowDown twice selects second visible thread ("Beta deploy"), Enter opens it
    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(openSession).toHaveBeenCalledWith("s2");

    // Search for archived-only thread -> shows empty state with Clear filter + cross-tab Archived hint
    fireEvent.change(input, { target: { value: "billing" } });
    expect(screen.getByText("No matching threads")).toBeTruthy();
    const hintBtn = screen.getByRole("button", { name: /1 match in Archived/i });
    expect(hintBtn).toBeTruthy();

    // Clicking the Archived hint switches to Archived tab and reveals the archived match
    fireEvent.click(hintBtn);
    expect(screen.getByRole("button", { name: /Legacy billing migration/i })).toBeTruthy();

    // Search for non-existent query and click Clear filter
    fireEvent.change(input, { target: { value: "zzzz-no-match" } });
    expect(screen.getByText("No matching threads")).toBeTruthy();
    fireEvent.click(screen.getAllByRole("button", { name: "Clear filter" })[0]);
    expect(useAppStore.getState().searchQuery).toBe("");
  });

  it("floats attention threads with a dot and opens Archived from the list menu", () => {
    const nowSec = Math.floor(Date.now() / 1000);
    seedStore({
      sessionOrder: ["s-idle", "s-run", "s-wait", "s-fail", "s-inbox", "s-arch"],
      sessionsById: {
        "s-idle": makeSession({ session_id: "s-idle", title: "Idle chat", updated_at: nowSec }),
        "s-run": makeSession({ session_id: "s-run", title: "Running job", active: true, updated_at: nowSec - 10 }),
        "s-wait": makeSession({
          session_id: "s-wait",
          title: "Needs approval",
          pending_approval: { approval_id: "a1", action: "shell", detail: "rm -rf" },
          updated_at: nowSec - 20,
        }),
        "s-fail": makeSession({ session_id: "s-fail", title: "Failed run", lifecycle_status: "failed", updated_at: nowSec - 30 }),
        "s-inbox": makeSession({ session_id: "s-inbox", title: "Inbox ping", updated_at: nowSec - 40 }),
        "s-arch": makeSession({ session_id: "s-arch", title: "Archived notes", archived: true, updated_at: nowSec - 50 }),
      },
      runsById: {
        "s-run": makeRun("s-run", { status: "streaming" }),
      },
      workInbox: {
        attention: [{ id: "w1", session: "s-inbox", title: "Check report", kind: "approval", detail: "Review" }],
      },
    });

    render(<Sidebar />);
    expect(screen.queryByRole("tablist", { name: "Thread filter" })).toBeNull();
    const nav = screen.getByRole("navigation", { name: "Threads" });
    expect(within(nav).getByText("Needs attention")).toBeTruthy();
    const titles = within(nav).getAllByRole("button").map((button) => button.textContent);
    expect(titles.indexOf("Running job")).toBeLessThan(titles.indexOf("Idle chat"));
    expect(screen.queryByRole("button", { name: /Archived notes/i })).toBeNull();
    fireEvent.pointerDown(screen.getByRole("button", { name: "Thread list options" }), { button: 0, ctrlKey: false });
    fireEvent.click(screen.getByRole("menuitem", { name: "Archived threads" }));
    expect(screen.getByRole("button", { name: /Archived notes/i })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Running job/i })).toBeNull();
  });

  it("supports inline rename (Enter commits, Escape cancels) and inline delete confirmation (Escape/Cancel aborts, Delete confirms)", () => {
    const renameSession = vi.fn().mockResolvedValue(undefined);
    const deleteSession = vi.fn().mockResolvedValue(undefined);

    seedStore({
      renameSession,
      deleteSession,
      sessionOrder: ["s1"],
      sessionsById: {
        s1: makeSession({ session_id: "s1", title: "Original title" }),
      },
    });

    render(<Sidebar />);

    // Double-click title -> inline rename, Escape cancels without calling renameSession
    fireEvent.doubleClick(screen.getByRole("button", { name: "Original title" }));
    const renameInput = screen.getByRole("textbox", { name: "Rename thread" });
    fireEvent.change(renameInput, { target: { value: "Aborted title" } });
    fireEvent.keyDown(renameInput, { key: "Escape" });
    expect(renameSession).not.toHaveBeenCalled();
    expect(screen.queryByRole("textbox", { name: "Rename thread" })).toBeNull();

    // Double-click title again -> Enter commits rename
    fireEvent.doubleClick(screen.getByRole("button", { name: "Original title" }));
    const renameInput2 = screen.getByRole("textbox", { name: "Rename thread" });
    fireEvent.change(renameInput2, { target: { value: "Polished title" } });
    fireEvent.keyDown(renameInput2, { key: "Enter" });
    expect(renameSession).toHaveBeenCalledWith("s1", "Polished title");

    // Open thread options menu -> click Delete -> inline confirm appears; Escape dismisses
    const optionsBtn = screen.getByRole("button", { name: "Thread options" });
    fireEvent.pointerDown(optionsBtn, { button: 0, ctrlKey: false });
    fireEvent.click(screen.getByRole("menuitem", { name: /Delete/i }));
    expect(screen.getByText("Delete thread?")).toBeTruthy();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByText("Delete thread?")).toBeNull();
    expect(deleteSession).not.toHaveBeenCalled();

    // Trigger Delete confirm again -> Cancel aborts
    fireEvent.pointerDown(screen.getByRole("button", { name: "Thread options" }), { button: 0, ctrlKey: false });
    fireEvent.click(screen.getByRole("menuitem", { name: /Delete/i }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByText("Delete thread?")).toBeNull();
    expect(deleteSession).not.toHaveBeenCalled();

    // Trigger Delete confirm again -> Delete confirms
    fireEvent.pointerDown(screen.getByRole("button", { name: "Thread options" }), { button: 0, ctrlKey: false });
    fireEvent.click(screen.getByRole("menuitem", { name: /Delete/i }));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(deleteSession).toHaveBeenCalledWith("s1");
  });

  it("renders Load more threads pagination button and invokes loadMoreSessions()", () => {
    const loadMoreSessions = vi.fn().mockResolvedValue(undefined);
    seedStore({
      sessionsNextOffset: 25,
      loadingMoreSessions: false,
      loadMoreSessions,
      sessionOrder: ["s1"],
      sessionsById: { s1: makeSession({ session_id: "s1", title: "Thread 1" }) },
    });

    const { rerender } = render(<Sidebar />);
    const loadMoreBtn = screen.getByRole("button", { name: "Load more threads" });
    fireEvent.click(loadMoreBtn);
    expect(loadMoreSessions).toHaveBeenCalledTimes(1);

    // Loading state disables the button and shows Loading…
    act(() => {
      useAppStore.setState({ loadingMoreSessions: true } as Partial<ReturnType<typeof useAppStore.getState>>);
    });
    rerender(<Sidebar />);
    const loadingBtn = screen.getByRole("button", { name: /Loading/i });
    expect((loadingBtn as HTMLButtonElement).disabled).toBe(true);
  });

  it("renders collapsed icon rail with Expand, New thread, Command palette, Inbox badge, Knowledge, and Settings", () => {
    const setSidebarOpen = vi.fn();
    const createSession = vi.fn().mockResolvedValue(null);
    const setCommandPaletteOpen = vi.fn();

    seedStore({
      setSidebarOpen,
      createSession,
      setCommandPaletteOpen,
      activeView: "settings",
      meta: { brand: "Kageha", runtime: "rust", features: {} },
      notifications: [{ id: "n1", kind: "info", title: "Done", body: "", status: "unread", created_at: 1 }],
      workInbox: { attention: [{ id: "a1", session: "s1", title: "Approve", kind: "approval", detail: "" }] },
    });

    render(<Sidebar collapsed />);

    fireEvent.click(screen.getByRole("button", { name: "Expand sidebar" }));
    expect(setSidebarOpen).toHaveBeenCalledWith(true);

    fireEvent.click(screen.getByRole("button", { name: "New thread" }));
    expect(createSession).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Command palette (⌘K)" }));
    expect(setCommandPaletteOpen).toHaveBeenCalledWith(true);

    const inboxBtn = screen.getByRole("button", { name: "Inbox & Schedules (2)" });
    expect(inboxBtn).toBeTruthy();
    expect(inboxBtn.textContent).toContain("2");

    expect(screen.getByRole("button", { name: "Knowledge" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Switch to light mode" })).toBeTruthy();

    const settingsBtn = screen.getByRole("button", { name: "Settings" });
    expect(settingsBtn.getAttribute("aria-current")).toBe("page");
  });

  it("renders labeled workspace nav with non-overlapping Inbox & Schedules badge and highlights active view", () => {
    seedStore({
      activeView: "knowledge",
      notifications: [
        { id: "n1", kind: "info", title: "N1", body: "", status: "unread", created_at: 1 },
        { id: "n2", kind: "info", title: "N2", body: "", status: "unread", created_at: 2 },
      ],
      workInbox: {
        attention: [{ id: "w1", session: "s1", title: "Approve", kind: "approval", detail: "" }],
      },
    });

    const { rerender } = render(<Sidebar />);
    const workspaceNav = screen.getByRole("navigation", { name: "Workspace" });

    const inboxBtn = within(workspaceNav).getByRole("button", { name: /Inbox & Schedules/i });
    expect(within(inboxBtn).getByText("3")).toBeTruthy();

    const knowledgeBtn = within(workspaceNav).getByRole("button", { name: "Knowledge" });
    expect(knowledgeBtn.getAttribute("aria-current")).toBe("page");

    const settingsBtn = screen.getByRole("button", { name: "Settings" });
    expect(settingsBtn.getAttribute("aria-current")).toBeNull();

    // Switching activeView to settings highlights Settings and clears Knowledge highlight
    act(() => {
      useAppStore.setState({ activeView: "settings" });
    });
    rerender(<Sidebar />);
    expect(screen.getByRole("button", { name: "Settings" }).getAttribute("aria-current")).toBe("page");
    expect(within(workspaceNav).getByRole("button", { name: "Knowledge" }).getAttribute("aria-current")).toBeNull();
  });

  it("matches search across persona, project, model, and status keywords and resets Archived tab when an active thread opens", () => {
    const nowSec = Math.floor(Date.now() / 1000);
    seedStore({
      agents: [{ id: "architect", name: "Systems Architect" }],
      sessionOrder: ["s-remote", "s-arch", "s-new"],
      sessionsById: {
        "s-remote": {
          ...makeSession({
            session_id: "s-remote",
            title: "Infra debug",
            persona_id: "architect",
            model_override: "claude-opus-4",
            project: { id: "p1", name: "Payments", color: "#34d399" },
            remote_active: true,
            updated_at: nowSec,
          }),
          task_plan: { done: 3, total: 5 },
        } as SessionSummary,
        "s-arch": makeSession({ session_id: "s-arch", title: "Old draft", archived: true, updated_at: nowSec - 60 }),
        "s-new": makeSession({ session_id: "s-new", title: "Fresh thread", updated_at: nowSec - 30 }),
      },
    });

    const { rerender } = render(<Sidebar />);
    // Micro-meta hides workspace basename and numeric plan ratio, keeping Remote, persona, and project
    expect(screen.getByText("Kageha")).toBeTruthy();
    expect(screen.queryByText("kageha_rust")).toBeNull();
    expect(screen.queryByText("3/5")).toBeNull();
    expect(screen.getByText("Remote")).toBeTruthy();
    expect(screen.getByText("Systems Architect")).toBeTruthy();
    expect(screen.getByText("Payments")).toBeTruthy();

    const input = screen.getByRole("textbox", { name: "Filter threads" });
    for (const q of ["Systems Architect", "Payments", "claude-opus", "remote"]) {
      fireEvent.change(input, { target: { value: q } });
      expect(screen.getByRole("button", { name: /Infra debug/i })).toBeTruthy();
      expect(screen.queryByRole("button", { name: /Fresh thread/i })).toBeNull();
    }
    fireEvent.keyDown(input, { key: "Escape" });
    expect(useAppStore.getState().searchQuery).toBe("");

    // Switch to Archived, then simulate createSession activating a non-archived thread -> auto-resets to All
    fireEvent.pointerDown(screen.getByRole("button", { name: "Thread list options" }), { button: 0, ctrlKey: false });
    fireEvent.click(screen.getByRole("menuitem", { name: "Archived threads" }));
    expect(screen.getByRole("button", { name: /Old draft/i })).toBeTruthy();

    act(() => {
      useAppStore.setState({ activeSessionId: "s-new" });
    });
    rerender(<Sidebar />);
    expect(screen.getByRole("button", { name: /Fresh thread/i })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Old draft/i })).toBeNull();
  });

  it("puts actions before models and can find the final model in the palette", () => {
    const setSessionModel = vi.fn();
    seedStore({ commandPaletteOpen: true, setSessionModel,
      models: { default: "fixture/0", models: [], all: Array.from({ length: 30 }, (_, i) => ({ id: `fixture/${i}`, display_name: `Fixture ${i}`, ready: true })) },
    });
    render(<CommandPalette />);
    const options = screen.getAllByRole("option");
    expect(options[0].textContent).toContain("New Thread");
    expect(options[options.length - 1].textContent).toContain("Fixture 29");
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "Fixture 29" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(setSessionModel).toHaveBeenCalledWith("fixture/29");
  });

  it("collapses and expands date groups, persists state, and auto-expands during search", () => {
    localStorage.removeItem("kageha.sidebarCollapsedGroups.v1");
    const nowSec = Math.floor(Date.now() / 1000);
    seedStore({
      sessionOrder: ["s-today", "s-old"],
      sessionsById: {
        "s-today": makeSession({ session_id: "s-today", title: "Today work", updated_at: nowSec }),
        "s-old": makeSession({ session_id: "s-old", title: "Old archive", updated_at: nowSec - 86400 * 30 }),
      },
    });
    render(<Sidebar />);
    const todayToggle = screen.getByRole("button", { name: /^Today$/ });
    expect(todayToggle.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(todayToggle);
    expect(todayToggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("button", { name: /Today work/ })).toBeNull();
    expect(screen.getByRole("button", { name: /Old archive/ })).toBeTruthy();

    // Filtering expands collapsed groups so matches stay visible
    fireEvent.change(screen.getByRole("textbox", { name: "Filter threads" }), { target: { value: "Today work" } });
    expect(screen.getByRole("button", { name: /Today work/ })).toBeTruthy();
    localStorage.removeItem("kageha.sidebarCollapsedGroups.v1");
  });
});

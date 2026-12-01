import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useAppStore } from "../../store";
import { Sidebar } from "./Sidebar";

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

describe("workspace navigation", () => {
  it.each([false, true])("keeps Extensions in Settings when collapsed=%s", (collapsed) => {
    vi.stubGlobal("localStorage", { getItem: () => null, setItem: vi.fn() });
    useAppStore.setState({
      sessions: [], personas: [], teams: [], projects: [],
      meta: { features: { jobs: true, extensions: true, attach: true } },
      personaEditor: null, loadProjects: vi.fn().mockResolvedValue(undefined),
    });
    render(<Sidebar open collapsed={collapsed} />);

    const workspace = screen.getByRole("region", { name: "Workspace" });
    fireEvent.click(within(workspace).getByRole("button", { name: /^Workspace/ }));
    expect(within(workspace).queryByRole("button", { name: "Extensions" })).not.toBeInTheDocument();
    expect(within(workspace).getByRole("button", { name: "Jobs" })).toBeInTheDocument();
    expect(within(workspace).getByRole("button", { name: "Attach" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Settings" })).toBeInTheDocument();
    if (collapsed) {
      const rail = screen.getByRole("complementary", { name: "Collapsed sidebar" });
      expect(within(rail).queryByTitle("Extensions")).not.toBeInTheDocument();
      expect(within(rail).getByTitle("Jobs")).toBeInTheDocument();
    }
  });

  it("navigates when clicking collapsed rail icons and resets session on Command Center", () => {
    const newChat = vi.fn().mockResolvedValue(undefined);
    const onAgentSelect = vi.fn();
    vi.stubGlobal("localStorage", { getItem: () => null, setItem: vi.fn() });
    useAppStore.setState({
      sessions: [], personas: [], teams: [], projects: [], sessionId: "active-session",
      meta: { features: { jobs: true, worktrees: true, peers: false } },
      personaEditor: null, newChat, loadProjects: vi.fn().mockResolvedValue(undefined),
    });
    render(<Sidebar open collapsed onAgentSelect={onAgentSelect} />);

    expect(screen.queryByRole("button", { name: "Agent Network" })).not.toBeInTheDocument();
    const rail = screen.getByRole("complementary", { name: "Collapsed sidebar" });
    fireEvent.click(within(rail).getByTitle("Jobs"));
    expect(onAgentSelect).toHaveBeenCalledWith("jobs");
    fireEvent.click(within(rail).getByTitle("Command Center"));
    expect(onAgentSelect).toHaveBeenCalledWith("command-center");
    expect(newChat).toHaveBeenCalledOnce();
  });
});

describe("minimizing the sidebar", () => {
  it.each([390, 768, 820, 1023, 1024, 1180, 1440])(
    "uses the visible navigation layout at %ipx",
    (width) => {
      vi.stubGlobal("matchMedia", () => ({ matches: width <= 1023 }));
      useAppStore.setState({
        sessions: [], personas: [], teams: [], projects: [], meta: null,
        personaEditor: null, loadProjects: vi.fn().mockResolvedValue(undefined),
      });
      const onClose = vi.fn();
      const onToggleCollapse = vi.fn();
      render(<Sidebar open collapsed={false} onClose={onClose} onToggleCollapse={onToggleCollapse} />);

      fireEvent.click(screen.getByRole("button", { name: "Collapse sidebar" }));

      expect(onClose).toHaveBeenCalledTimes(width <= 1023 ? 1 : 0);
      expect(onToggleCollapse).toHaveBeenCalledTimes(width <= 1023 ? 0 : 1);
    },
  );
});

describe("opening sidebar threads", () => {
  it("starts a thread from the Threads heading while the list is collapsed", async () => {
    const previousNewChat = useAppStore.getState().newChat;
    const newChat = vi.fn().mockResolvedValue(undefined);
    const onClose = vi.fn();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => key === "kageha.sidebar.threads" ? "1" : null,
      setItem: vi.fn(),
    });
    useAppStore.setState({
      sessions: [], personas: [], teams: [], projects: [], meta: null,
      selectedProjectId: null, personaEditor: null, newChat,
      loadProjects: vi.fn().mockResolvedValue(undefined),
    });
    try {
      render(<Sidebar open collapsed={false} onClose={onClose} />);

      const threads = within(screen.getByRole("region", { name: "Threads" }));
      expect(threads.getByRole("button", { name: "Threads" })).toHaveAttribute("aria-expanded", "false");
      fireEvent.click(threads.getByRole("button", { name: "New thread" }));

      expect(newChat).toHaveBeenCalledOnce();
      await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
    } finally {
      cleanup();
      useAppStore.setState({ newChat: previousNewChat });
    }
  });

  it("closes the drawer and leaves resource panels before session loading completes", () => {
    const openSession = vi.fn(() => new Promise<void>(() => {}));
    const onClose = vi.fn();
    const onAgentSelect = vi.fn();
    useAppStore.setState({
      sessions: [{ session_id: "saved-thread", title: "Saved conversation" }],
      sessionId: null, personas: [], teams: [], projects: [], meta: null,
      selectedProjectId: null, personaEditor: null, openSession,
      loadProjects: vi.fn().mockResolvedValue(undefined),
    });
    render(<Sidebar open collapsed={false} onClose={onClose} onAgentSelect={onAgentSelect} />);

    fireEvent.click(screen.getByRole("button", { name: /^Saved conversation/ }));

    expect(openSession).toHaveBeenCalledWith("saved-thread");
    expect(onClose).toHaveBeenCalledOnce();
    expect(onAgentSelect).toHaveBeenCalledWith("command-center");
  });
});

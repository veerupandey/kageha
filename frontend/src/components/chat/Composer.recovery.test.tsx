import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { api, ApiError } from "../../lib/api";
import { clearComposerRecovery, DRAFT_STORAGE_KEY } from "../../lib/composerDraftStorage";
import { useAppStore } from "../../store/appStore";
import { Composer } from "./Composer";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

const initialActions = (() => {
  const s = useAppStore.getState();
  return {
    boot: s.boot, createSession: s.createSession, openSession: s.openSession,
    deleteSession: s.deleteSession, sendMessage: s.sendMessage, steerMessage: s.steerMessage,
    answerQuestion: s.answerQuestion, cancelTurn: s.cancelTurn, setComposerDraft: s.setComposerDraft,
    updateComposerDraft: s.updateComposerDraft, openStageTab: s.openStageTab, setSessionModel: s.setSessionModel,
  };
})();

function resetStore(overrides: Record<string, unknown> = {}) {
  clearComposerRecovery();
  window.history.replaceState(null, "", "/");
  useAppStore.setState({
    ...initialActions,
    booted: true, bootError: null, activeSessionId: "s_old",
    sessionsById: { s_old: { session_id: "s_old", thread_id: "t_old", title: "Old thread", updated_at: 10 } },
    sessionOrder: ["s_old"],
    detailsById: { s_old: { session_id: "s_old", updated_at: 10, messages: [] } },
    runsById: {
      s_old: {
        sessionId: "s_old", status: "idle", turnId: "turn_old", cursor: 4,
        liveText: "Completed work", liveThinking: "", activityLabel: null,
        tools: {}, toolOrder: [], workers: [], pendingApproval: null,
        browserHandoff: null, taskPlan: null, error: null,
      },
    },
    composerDrafts: {},
    models: { models: ["m1", "m2"], all: [{ id: "m1", display_name: "M1", ready: true }, { id: "m2", display_name: "M2", ready: true }], default: "m1" },
    selectedModel: "m1", selectedPersonaId: "main", agents: [{ id: "main", name: "Kageha" }],
    slashCatalog: { commands: [] }, permissions: null, toasts: [],
    ...overrides,
  });
}

describe("Composer draft recovery", () => {
  beforeEach(() => { vi.restoreAllMocks(); resetStore(); });
  afterEach(() => { cleanup(); clearComposerRecovery(); });

  it("handles rapid New thread -> model pick -> type -> Enter and preserves failed draft without locking", async () => {
    const createDef = deferred<{ session_id: string; thread_id: string; title: string | null }>();
    const createSpy = vi.spyOn(api, "createSession").mockReturnValueOnce(createDef.promise as ReturnType<typeof api.createSession>);
    const setModelSpy = vi.spyOn(api, "setSessionModel").mockResolvedValue({ model_override: "m2" });
    const startSpy = vi.spyOn(api, "startTurn").mockRejectedValueOnce(new ApiError(409, "Invalid model selected"));
    vi.spyOn(api, "getPermissions").mockResolvedValue({ scope: "auto" } as never);
    vi.spyOn(api, "getSessionEvents").mockResolvedValue({ events: [] });

    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });

    act(() => {
      void useAppStore.getState().createSession();
      void useAppStore.getState().setSessionModel("m2");
      fireEvent.change(input, { target: { value: "Rapid first prompt" } });
      fireEvent.keyDown(input, { key: "Enter" });
      fireEvent.keyDown(input, { key: "Enter" });
    });

    expect(useAppStore.getState().activeSessionId).toBeNull();
    expect(createSpy).toHaveBeenCalledTimes(1);

    await act(async () => {
      createDef.resolve({ session_id: "s_new", thread_id: "web-s_new", title: null });
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(setModelSpy).toHaveBeenCalledWith("s_new", "m2");
    expect(startSpy).toHaveBeenCalledTimes(1);
    expect(useAppStore.getState().activeSessionId).toBe("s_new");
    expect(useAppStore.getState().composerDrafts.s_new?.text).toBe("Rapid first prompt");
    expect(useAppStore.getState().composerDrafts.s_new?.sendError).toBe("Invalid model selected");
    expect(screen.queryByRole("button", { name: "Unlock draft" })).toBeNull();
    expect(sessionStorage.getItem(DRAFT_STORAGE_KEY)).toContain("Rapid first prompt");
  });

  it("never shows Unlock draft while a send is in flight or after a network error, and allows immediate retry", async () => {
    const pending = deferred<{ session_id: string; turn_id: string; after_sequence: number }>();
    const startSpy = vi.spyOn(api, "startTurn").mockReturnValueOnce(pending.promise);
    vi.spyOn(api, "getSessionEvents").mockResolvedValue({ events: [] });

    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "Deploy now" } });
    act(() => { fireEvent.keyDown(input, { key: "Enter" }); });

    // In-flight request never renders an "Unlock draft" alert.
    expect(screen.queryByRole("button", { name: "Unlock draft" })).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();

    await act(async () => { pending.reject(new Error("Network lost")); });
    expect(screen.queryByRole("button", { name: "Unlock draft" })).toBeNull();
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Deploy now");

    // User can edit and resend right away without manual unlock.
    startSpy.mockResolvedValueOnce({ session_id: "s_old", turn_id: "t_2", after_sequence: 5 });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(startSpy).toHaveBeenCalledTimes(2);
    expect(useAppStore.getState().composerDrafts.s_old).toBeUndefined();
  });

  it("preserves provisional draft on creation failure or navigation, and keeps async edits across submit", async () => {
    const createSpy = vi.spyOn(api, "createSession").mockRejectedValueOnce(new Error("Offline"));
    render(<Composer />);
    act(() => {
      void useAppStore.getState().createSession();
      fireEvent.change(screen.getByRole("textbox", { name: "Message" }), { target: { value: "Keep me" } });
    });
    await act(async () => { await Promise.resolve(); });
    expect(useAppStore.getState().composerDrafts[""]?.text).toBe("Keep me");

    const slowCreate = deferred<{ session_id: string; thread_id: string; title: string | null }>();
    createSpy.mockReturnValueOnce(slowCreate.promise as ReturnType<typeof api.createSession>);
    vi.spyOn(api, "getPermissions").mockResolvedValue({ scope: "auto" } as never);
    vi.spyOn(api, "getSession").mockResolvedValue({ session_id: "s_old", updated_at: 10, messages: [] });
    vi.spyOn(api, "getSessionEvents").mockResolvedValue({ events: [] });
    vi.spyOn(api, "getSessionState").mockResolvedValue({});

    act(() => { void useAppStore.getState().createSession(); });
    await act(async () => { await useAppStore.getState().openSession("s_old"); });
    await act(async () => { slowCreate.resolve({ session_id: "s_late", thread_id: "web-s_late", title: null }); });
    expect(useAppStore.getState().composerDrafts[""]?.text).toBe("Keep me");
    expect(useAppStore.getState().composerDrafts.s_late).toBeUndefined();

    const startDef = deferred<{ session_id: string; turn_id: string; after_sequence: number }>();
    vi.spyOn(api, "startTurn").mockReturnValueOnce(startDef.promise);
    const sending = useAppStore.getState().sendMessage("Original A", { sessionId: "s_old", textRevision: 0 });
    useAppStore.getState().updateComposerDraft("s_old", (d) => ({ ...d, text: "Async edit B" }));
    await act(async () => {
      startDef.resolve({ session_id: "s_old", turn_id: "t_done", after_sequence: 9 });
      expect(await sending).toBe(true);
    });
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Async edit B");
  });

  it("handles answered_question, steer errors, and logout cookie cleanup", async () => {
    vi.spyOn(api, "startTurn").mockResolvedValueOnce({ ok: true, answered_question: "q1", turn_id: "t_live", resumed_live: true });
    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "My fallback answer" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(useAppStore.getState().composerDrafts.s_old).toBeUndefined();
    expect(useAppStore.getState().runsById.s_old?.status).toBe("streaming");

    vi.spyOn(api, "steerTurn").mockRejectedValueOnce(new ApiError(409, "No active turn"));
    fireEvent.change(input, { target: { value: "Steer note" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Steer note");
    expect(useAppStore.getState().composerDrafts.s_old?.sendError).toBe("No active turn");

    sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify({ s_old: "Pre-logout" }));
    document.cookie = "kageha_logged_out=1; Path=/; SameSite=Strict";
    vi.spyOn(api, "bootstrap").mockResolvedValueOnce({ sessions: { sessions: [] }, models: { models: [] }, agents: [] } as never);
    await act(async () => { await useAppStore.getState().boot(); });
    expect(useAppStore.getState().composerDrafts).toEqual({});
    expect(document.cookie).not.toContain("kageha_logged_out=1");
  });
});

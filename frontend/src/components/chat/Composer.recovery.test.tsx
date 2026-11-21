import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { api, ApiError } from "../../lib/api";
import { clearComposerRecovery, DRAFT_STORAGE_KEY, DRAFT_TTL_MS, flushComposerDraftPersistence, LOGOUT_BROADCAST_KEY } from "../../lib/composerDraftStorage";
import { EMPTY_COMPOSER_DRAFT, useAppStore } from "../../store/appStore";
import { useCanvasAction } from "../inspector/canvasShared";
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
    boot: s.boot,
    createSession: s.createSession,
    openSession: s.openSession,
    deleteSession: s.deleteSession,
    sendMessage: s.sendMessage,
    steerMessage: s.steerMessage,
    answerQuestion: s.answerQuestion,
    cancelTurn: s.cancelTurn,
    unlockComposerAttempt: s.unlockComposerAttempt,
    enableSendWithoutStorage: s.enableSendWithoutStorage,
    setComposerDraft: s.setComposerDraft,
    updateComposerDraft: s.updateComposerDraft,
    openStageTab: s.openStageTab,
    setSessionModel: s.setSessionModel,
  };
})();

function resetStore(overrides: Record<string, unknown> = {}) {
  clearComposerRecovery();
  localStorage.clear();
  window.history.replaceState(null, "", "/");
  useAppStore.setState({
    ...initialActions,
    booted: true,
    bootError: null,
    activeSessionId: "s_old",
    sessionsById: {
      s_old: { session_id: "s_old", thread_id: "t_old", title: "Old thread", updated_at: 10 },
    },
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
    draftStorageAvailable: true,
    allowSendWithoutStorage: false,
    models: { models: ["m1", "m2"], all: [{ id: "m1", display_name: "M1", ready: true }, { id: "m2", display_name: "M2", ready: true }], default: "m1" },
    selectedModel: "m1",
    selectedPersonaId: "main",
    agents: [{ id: "main", name: "Kageha" }],
    slashCatalog: { commands: [] },
    permissions: null,
    toasts: [],
    ...overrides,
  });
}

describe("Composer & store compact recovery", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    resetStore();
  });

  afterEach(() => {
    cleanup();
    clearComposerRecovery();
    localStorage.clear();
  });

  it("handles rapid New thread -> model pick -> type -> Enter with 1 creation, 1 POST, preserves rejected draft on reload & prior run", async () => {
    const createDef = deferred<{ session_id: string; thread_id: string; title: string | null }>();
    const createSpy = vi.spyOn(api, "createSession").mockReturnValueOnce(createDef.promise as ReturnType<typeof api.createSession>);
    const setModelSpy = vi.spyOn(api, "setSessionModel").mockResolvedValue({ model_override: "m2" });
    const startSpy = vi.spyOn(api, "startTurn").mockRejectedValueOnce(new ApiError(409, "Invalid model selected"));
    vi.spyOn(api, "getPermissions").mockResolvedValue({ scope: "auto" } as never);
    vi.spyOn(api, "getSessionEvents").mockResolvedValue({ events: [] });

    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });

    // Rapid + New thread switches immediately to provisional "", then user picks model, types, and hits Enter twice before create resolves.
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

    expect(createSpy).toHaveBeenCalledTimes(1);
    expect(setModelSpy).toHaveBeenCalledWith("s_new", "m2");
    expect(startSpy).toHaveBeenCalledTimes(1);
    expect(startSpy).toHaveBeenCalledWith(expect.objectContaining({
      session_id: "s_new",
      message: "Rapid first prompt",
      model: "m2",
    }));
    expect(useAppStore.getState().activeSessionId).toBe("s_new");
    expect(useAppStore.getState().composerDrafts.s_new?.text).toBe("Rapid first prompt");
    expect(useAppStore.getState().composerDrafts.s_new?.attempt).toBeUndefined();
    expect(useAppStore.getState().composerDrafts.s_new?.sendError).toBe("Invalid model selected");
    expect(useAppStore.getState().composerDrafts[""]).toBeUndefined();
    expect(useAppStore.getState().runsById.s_old?.status).toBe("idle");

    // Simulate reload: persisted rejected draft on s_new survives reload without auto-POST.
    const savedRaw = sessionStorage.getItem(DRAFT_STORAGE_KEY);
    expect(savedRaw).toContain("Rapid first prompt");
    vi.resetModules();
    sessionStorage.setItem(DRAFT_STORAGE_KEY, savedRaw!);
    const { api: freshApi } = await import("../../lib/api");
    const freshStart = vi.spyOn(freshApi, "startTurn");
    const { useAppStore: freshStore } = await import("../../store/appStore");
    expect(freshStore.getState().composerDrafts.s_new?.text).toBe("Rapid first prompt");
    expect(freshStart).not.toHaveBeenCalled();
  });

  it("keeps provisional draft safe when session creation fails or user navigates away before creation resolves", async () => {
    const createSpy = vi.spyOn(api, "createSession").mockRejectedValueOnce(new Error("Offline"));
    render(<Composer />);
    act(() => {
      void useAppStore.getState().createSession();
      fireEvent.change(screen.getByRole("textbox", { name: "Message" }), { target: { value: "Keep me" } });
    });
    await act(async () => { await Promise.resolve(); });
    expect(useAppStore.getState().activeSessionId).toBeNull();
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

    expect(useAppStore.getState().activeSessionId).toBe("s_old");
    expect(useAppStore.getState().composerDrafts[""]?.text).toBe("Keep me");
    expect(useAppStore.getState().composerDrafts.s_late).toBeUndefined();
  });

  it("locks uncertain failures without receipt polling or auto-replay, and requires explicit two-step manual unlock", async () => {
    const startTurn = vi.fn().mockRejectedValue(new Error("Network lost"));
    vi.spyOn(api, "startTurn").mockImplementation(startTurn);

    resetStore({ activeSessionId: "s_old" });
    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "Send money" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });

    expect(startTurn).toHaveBeenCalledTimes(1);
    const attempt = useAppStore.getState().composerDrafts.s_old?.attempt;
    expect(attempt?.kind).toBe("turn");
    expect(screen.getByRole("alert").textContent).toContain("Submission outcome is uncertain and may have been received");
    expect(screen.queryByRole("button", { name: "Check receipt" })).toBeNull();

    // Edits, model change, Enter, alternate callers (starter chip/canvas), and thread deletion are blocked cleanly.
    fireEvent.change(input, { target: { value: "Edited while locked" } });
    act(() => { useAppStore.setState({ selectedModel: "m2" }); });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    const blocked = await useAppStore.getState().sendMessage("Starter chip prompt", { sessionId: "s_old" });
    expect(blocked).toBe(false);
    expect(startTurn).toHaveBeenCalledTimes(1);

    const deleteSpy = vi.spyOn(api, "deleteSession");
    await act(async () => { await useAppStore.getState().deleteSession("s_old"); });
    expect(deleteSpy).not.toHaveBeenCalled();

    // Two-step manual unlock preserves edited text without auto-sending.
    fireEvent.click(screen.getByRole("button", { name: "Unlock draft" }));
    expect(useAppStore.getState().composerDrafts.s_old?.attempt?.id).toBe(attempt?.id);
    fireEvent.click(screen.getByRole("button", { name: "Confirm unlock" }));
    expect(useAppStore.getState().composerDrafts.s_old?.attempt).toBeUndefined();
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Edited while locked");
    expect(startTurn).toHaveBeenCalledTimes(1);
  });

  it("keeps verification-code and active-handoff 409 failures locked so browser input cannot be blindly repeated (P1 #1)", async () => {
    const startTurn = vi.fn().mockRejectedValue(new ApiError(409, "Model changed"));
    vi.spyOn(api, "startTurn").mockImplementation(startTurn);

    // Verification code pattern with /machine prefix and Unicode whitespace matches Rust backend normalization.
    resetStore({ activeSessionId: "s_old" });
    await act(async () => {
      const ok = await useAppStore.getState().sendMessage("  /machine\u2003 482-913", { sessionId: "s_old" });
      expect(ok).toBe(false);
    });
    expect(useAppStore.getState().composerDrafts.s_old?.attempt?.kind).toBe("turn");

    // Active browser handoff keeps arbitrary prompt 409 locked too.
    resetStore({
      activeSessionId: "s_old",
      runsById: {
        s_old: {
          sessionId: "s_old", status: "idle", turnId: "turn_old", cursor: 4,
          liveText: "", liveThinking: "", activityLabel: null,
          tools: {}, toolOrder: [], workers: [], pendingApproval: null,
          browserHandoff: { id: "h1", status: "taken" } as never, taskPlan: null, error: null,
        },
      },
    });
    await act(async () => {
      const ok = await useAppStore.getState().sendMessage("Regular text", { sessionId: "s_old" });
      expect(ok).toBe(false);
    });
    expect(useAppStore.getState().composerDrafts.s_old?.attempt?.kind).toBe("turn");
  });

  it("handles HEAD answered_question fallback (no session_id), steer/answer errors, and async text edits (P1 #2)", async () => {
    // 1. Composer fallback answered_question response omits session_id -> clears draft & updates run without error/lock.
    vi.spyOn(api, "startTurn").mockResolvedValueOnce({
      ok: true, answered_question: "q1", turn_id: "t_live", resumed_live: true,
    });
    resetStore({ activeSessionId: "s_old" });
    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "My fallback answer" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(useAppStore.getState().composerDrafts.s_old).toBeUndefined();
    expect(useAppStore.getState().runsById.s_old?.turnId).toBe("t_live");
    expect(useAppStore.getState().runsById.s_old?.status).toBe("streaming");

    // 2. Steer 409 clears lock cleanly so user can recover; 500 stays locked.
    vi.spyOn(api, "steerTurn").mockRejectedValueOnce(new ApiError(409, "No active turn"));
    fireEvent.change(input, { target: { value: "Steer note" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(useAppStore.getState().composerDrafts.s_old?.attempt).toBeUndefined();
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Steer note");

    // 3. Direct blocking question enforces 4096 UTF-8 bytes and unlocks on 404 while keeping draft.
    act(() => {
      useAppStore.setState((s) => ({
        runsById: {
          s_old: {
            ...s.runsById.s_old, status: "idle",
            pendingApproval: { approval_id: "q_block", action: "ask_human", detail: "Pick one", question: "Pick one", nonblocking: false },
          },
        },
      }));
    });
    fireEvent.change(input, { target: { value: "x".repeat(4097) } });
    const answerSpy = vi.spyOn(api, "answerQuestion");
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(answerSpy).not.toHaveBeenCalled();

    answerSpy.mockRejectedValueOnce(new ApiError(404, "Question expired"));
    fireEvent.change(input, { target: { value: "Valid answer" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(useAppStore.getState().composerDrafts.s_old?.attempt).toBeUndefined();
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Valid answer");

    // Recovery seeding distinguishes intentional empty edits from absent drafts; alternate callers seed before reload; TTL renews on edit/unlock.
    const startDef = deferred<{ session_id: string; turn_id: string; after_sequence: number }>();
    vi.spyOn(api, "startTurn").mockReturnValueOnce(startDef.promise);
    resetStore({ activeSessionId: "s_old" });
    const sending = useAppStore.getState().sendMessage("Original A", { sessionId: "s_old", textRevision: 0 });
    useAppStore.getState().updateComposerDraft("s_old", (d) => ({ ...d, text: "Async edit B" }));
    await act(async () => {
      startDef.resolve({ session_id: "s_old", turn_id: "t_done", after_sequence: 9 });
      expect(await sending).toBe(true);
    });
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Async edit B");
    expect(useAppStore.getState().composerDrafts.s_old?.attempt).toBeUndefined();

    // Erasing textarea while in-flight keeps draft empty on 409 rejection (does not resurrect erased text).
    const rejectDef = deferred<{ session_id: string; turn_id: string; after_sequence: number }>();
    vi.spyOn(api, "startTurn").mockReturnValueOnce(rejectDef.promise);
    resetStore({ activeSessionId: "s_old" });
    useAppStore.getState().updateComposerDraft("s_old", (d) => ({ ...d, text: "Erase me" }));
    const rev = useAppStore.getState().composerDrafts.s_old.revision;
    const rejecting = useAppStore.getState().sendMessage("Erase me", { sessionId: "s_old", textRevision: rev });
    useAppStore.getState().updateComposerDraft("s_old", (d) => ({ ...d, text: "" }));
    await act(async () => {
      rejectDef.reject(new ApiError(409, "Rejected"));
      expect(await rejecting).toBe(false);
    });
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("");

    // Alternate caller (starter chip) seeds prompt into sessionStorage BEFORE startTurn resolves, and refuses when composer already has a draft.
    const chipStartSpy = vi.spyOn(api, "startTurn").mockClear();
    resetStore({ activeSessionId: "s_old" });
    useAppStore.getState().updateComposerDraft("s_old", (d) => ({ ...d, text: "Unsent composer note" }));
    const blockedAlt = await useAppStore.getState().sendMessage("Canvas action B", { sessionId: "s_old" });
    expect(blockedAlt).toBe(false);
    expect(chipStartSpy).not.toHaveBeenCalled();
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Unsent composer note");
    expect(useAppStore.getState().composerDrafts.s_old?.attempt).toBeUndefined();

    const chipDef = deferred<{ session_id: string; turn_id: string; after_sequence: number }>();
    chipStartSpy.mockReturnValueOnce(chipDef.promise);
    resetStore({ activeSessionId: "s_old" });
    const chipSend = useAppStore.getState().sendMessage("Starter chip prompt");
    const savedMidFlight = JSON.parse(sessionStorage.getItem(DRAFT_STORAGE_KEY) ?? "{}") as Record<string, { text?: string; attempt?: { id?: string } }>;
    expect(savedMidFlight.s_old?.text).toBe("Starter chip prompt");
    expect(savedMidFlight.s_old?.attempt?.id).toBeTruthy();
    await act(async () => {
      chipDef.resolve({ session_id: "s_old", turn_id: "t_chip", after_sequence: 10 });
      expect(await chipSend).toBe(true);
    });
    expect(useAppStore.getState().composerDrafts.s_old).toBeUndefined();

    // Editing or unlocking a nearly-expired draft renews its 24h TTL.
    const almostExpired = Date.now() + 1000;
    resetStore({
      activeSessionId: "s_old",
      composerDrafts: {
        s_old: {
          ...EMPTY_COMPOSER_DRAFT, owner: "draft-exp", revision: 1, text: "Locked old draft",
          attempt: { id: "req_exp", textRevision: 1, kind: "turn" }, recoveryExpiresAt: almostExpired,
        },
      },
    });
    useAppStore.getState().unlockComposerAttempt("s_old");
    expect(useAppStore.getState().composerDrafts.s_old?.recoveryExpiresAt ?? 0).toBeGreaterThan(Date.now() + DRAFT_TTL_MS - 10_000);
  });

  it("cancels queued sends across logout/401, does not wipe drafts across tabs, and cleans on /logout cookie (P1 #3 & P2 #4)", async () => {
    // Multi-tab non-interference: writing a draft touches zero localStorage keys and focus never clears drafts.
    resetStore({ activeSessionId: "s_old" });
    render(<Composer />);
    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "Active draft" } });
    flushComposerDraftPersistence();
    expect(localStorage.getItem(LOGOUT_BROADCAST_KEY)).toBeNull();
    window.dispatchEvent(new Event("focus"));
    expect(useAppStore.getState().composerDrafts.s_old?.text).toBe("Active draft");

    // Queued send behind delayed modelSaves + cross-tab 401 -> zero POSTs even after modelSave resolves!
    const modelDef = deferred<{ model_override: string | null }>();
    vi.spyOn(api, "setSessionModel").mockReturnValueOnce(modelDef.promise);
    const startSpy = vi.spyOn(api, "startTurn");
    const savePromise = useAppStore.getState().setSessionModel("m2");
    const queuedSend = useAppStore.getState().sendMessage("Should never send after logout", {
      sessionId: "s_old",
      textRevision: useAppStore.getState().composerDrafts.s_old.revision,
    });

    // Cross-tab logout broadcast via storage event while modelSave is still pending.
    localStorage.setItem(LOGOUT_BROADCAST_KEY, "tab2-401");
    await act(async () => {
      window.dispatchEvent(new StorageEvent("storage", { key: LOGOUT_BROADCAST_KEY, newValue: "tab2-401" }));
    });
    expect(useAppStore.getState().composerDrafts).toEqual({});
    expect(sessionStorage.getItem(DRAFT_STORAGE_KEY)).toBeNull();

    await act(async () => {
      modelDef.resolve({ model_override: "m2" });
      await savePromise;
      expect(await queuedSend).toBe(false);
    });
    expect(startSpy).not.toHaveBeenCalled();

    // Delayed canvas action after cross-tab logout does NOT submit captured work after re-auth!
    const canvasDef = deferred<{ ok?: boolean; queued?: boolean; message?: string }>();
    const postCanvasSpy = vi.spyOn(api, "postCanvasAction").mockReturnValueOnce(canvasDef.promise);
    const { result: canvasAction } = renderHook(() => useCanvasAction({ sessionId: "s_old", blockId: "b1", version: 1 }));
    const canvasPromise = canvasAction.current.submit("approve");
    localStorage.setItem(LOGOUT_BROADCAST_KEY, "tab2-logout-canvas");
    await act(async () => {
      window.dispatchEvent(new StorageEvent("storage", { key: LOGOUT_BROADCAST_KEY, newValue: "tab2-logout-canvas" }));
    });
    await act(async () => {
      canvasDef.resolve({ ok: true, message: "Approve captured pre-logout" });
      expect(await canvasPromise).toBe(false);
    });
    expect(postCanvasSpy).toHaveBeenCalledTimes(1);
    expect(startSpy).not.toHaveBeenCalled();

    // Re-auth boot with kageha_logged_out=1 cookie clears stale sessionStorage and expires cookie.
    sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify({ s_old: { text: "Pre-logout", revision: 1, attachmentsOmitted: false, expiresAt: Date.now() + 60_000 } }));
    document.cookie = "kageha_logged_out=1; Path=/; SameSite=Strict";
    vi.spyOn(api, "bootstrap").mockResolvedValueOnce({
      sessions: { sessions: [], next_offset: null }, models: { models: [], all: [], default: "" }, agents: [], meta: { brand: "Kageha" }, slash_catalog: { commands: [] },
    } as never);
    await act(async () => { await useAppStore.getState().boot(); });
    expect(document.cookie).not.toContain("kageha_logged_out=1");
    expect(useAppStore.getState().composerDrafts).toEqual({});

    // Typing after re-auth is never frozen.
    fireEvent.change(input, { target: { value: "Fresh session typing" } });
    expect(useAppStore.getState().composerDrafts[""]?.text).toBe("Fresh session typing");
  });

  it("handles storage quota failure safely, preserves attachment review after reload, and moves upload owners across creation", async () => {
    resetStore({ activeSessionId: "s_old" });
    render(<Composer />);
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    });
    const startTurn = vi.spyOn(api, "startTurn").mockResolvedValue({ session_id: "s_old", turn_id: "t_ok", after_sequence: 1 });

    const input = screen.getByRole("textbox", { name: "Message" });
    fireEvent.change(input, { target: { value: "Need fallback send" } });
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(startTurn).not.toHaveBeenCalled();
    expect(screen.getByText(/Browser draft storage is unavailable/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Send without reload recovery" }));
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }); });
    expect(startTurn).toHaveBeenCalledTimes(1);
    setItem.mockRestore();

    // Omitted attachment review blocks send until explicit confirmation.
    act(() => {
      useAppStore.setState((s) => ({
        runsById: { s_old: { ...s.runsById.s_old, status: "idle" } },
        composerDrafts: {
          s_old: { ...EMPTY_COMPOSER_DRAFT, owner: "draft-9", text: "With omitted file", attachmentsOmitted: true, revision: 2 },
        },
      }));
    });
    expect((screen.getByRole("button", { name: "Send message" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Continue without previous files" }));
    expect(useAppStore.getState().composerDrafts.s_old?.attachmentsOmitted).toBe(false);

    // Upload on provisional "" migrates cleanly into newly created session.
    const upDef = deferred<{ path: string; filename: string }>();
    const createDef = deferred<{ session_id: string; thread_id: string; title: string | null }>();
    vi.spyOn(api, "createSession").mockReturnValueOnce(createDef.promise as ReturnType<typeof api.createSession>);
    vi.spyOn(api, "uploadFile").mockReturnValueOnce(upDef.promise as ReturnType<typeof api.uploadFile>);
    vi.spyOn(api, "getPermissions").mockResolvedValue({ scope: "auto" } as never);
    vi.spyOn(api, "getSessionEvents").mockResolvedValue({ events: [] });
    vi.spyOn(api, "getSessionState").mockResolvedValue({});

    act(() => { void useAppStore.getState().createSession(); });
    const fileInput = document.querySelector('input[type="file"]') as HTMLInputElement;
    fireEvent.change(fileInput, { target: { files: [new File(["hello"], "report.csv", { type: "text/csv" })] } });
    await act(async () => { createDef.resolve({ session_id: "s_up", thread_id: "web-s_up", title: null }); });
    await act(async () => { upDef.resolve({ path: "inputs/report.csv", filename: "report.csv" }); });
    expect(useAppStore.getState().composerDrafts.s_up?.attachments).toEqual([{ path: "inputs/report.csv", filename: "report.csv" }]);
    expect(useAppStore.getState().composerDrafts.s_up?.uploads).toBe(0);
  });
});

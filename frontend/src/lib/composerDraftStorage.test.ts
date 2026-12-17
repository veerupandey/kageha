import { beforeEach, describe, expect, it } from "vitest";
import {
  clearComposerRecovery, consumeLogoutCookie, DRAFT_STORAGE_KEY,
  persistComposerDrafts, restoreComposerDrafts,
} from "./composerDraftStorage";

describe("composerDraftStorage", () => {
  beforeEach(() => {
    clearComposerRecovery();
    document.cookie = "kageha_logged_out=; Path=/; Max-Age=0; SameSite=Strict";
  });

  it("persists and restores plain text drafts while skipping submitting and oversized entries", () => {
    persistComposerDrafts({
      s_keep: { text: "Draft text" },
      s_sending: { text: "In flight", submitting: true },
      s_big: { text: "x".repeat(100_005) },
      s_empty: { text: "" },
    });
    expect(restoreComposerDrafts()).toEqual({ s_keep: "Draft text" });
  });

  it("reads legacy v2 objects without restoring old attempt locks and drops corrupted payloads", () => {
    sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify({
      s_legacy: { text: "Legacy text", attempt: { id: "req_1", kind: "turn" } },
    }));
    expect(restoreComposerDrafts()).toEqual({ s_legacy: "Legacy text" });

    sessionStorage.setItem(DRAFT_STORAGE_KEY, "{not-json");
    expect(restoreComposerDrafts()).toEqual({});
    expect(sessionStorage.getItem(DRAFT_STORAGE_KEY)).toBeNull();
  });

  it("clears drafts on logout cookie and expires the cookie", () => {
    persistComposerDrafts({ s_1: { text: "Secret draft" } });
    document.cookie = "kageha_logged_out=1; Path=/; SameSite=Strict";
    expect(consumeLogoutCookie()).toBe(true);
    expect(restoreComposerDrafts()).toEqual({});
    expect(document.cookie).not.toContain("kageha_logged_out=1");
  });
});

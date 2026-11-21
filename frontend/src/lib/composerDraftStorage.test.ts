import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  broadcastLogout, clearComposerRecovery, consumeLogoutCookie, DRAFT_STORAGE_KEY, DRAFT_TTL_MS,
  hasNewLogoutBroadcast, isComposerAttemptPersisted, LOGOUT_BROADCAST_KEY, MAX_CHARS,
  MAX_ORDINARY_DRAFTS, persistComposerDrafts, restoreComposerDrafts, TAB_LOGOUT_SEEN_KEY,
} from "./composerDraftStorage";

describe("composerDraftStorage", () => {
  beforeEach(() => {
    clearComposerRecovery();
    localStorage.clear();
    document.cookie = "kageha_logged_out=; Path=/; Max-Age=0; SameSite=Strict";
  });

  afterEach(() => {
    vi.restoreAllMocks();
    clearComposerRecovery();
    localStorage.clear();
  });

  it("drops expired ordinary drafts and backward-skews clocks, while keeping unresolved locks non-expiring", () => {
    const now = Date.now();
    sessionStorage.setItem("kageha.composer.v1", JSON.stringify({ s_legacy: { text: "legacy" } }));
    sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify({
      s_expired: { text: "stale", revision: 1, attachmentsOmitted: false, expiresAt: now - 1000 },
      s_future: { text: "skewed", revision: 1, attachmentsOmitted: false, expiresAt: now + DRAFT_TTL_MS * 10 },
      s_locked: { text: "uncertain", revision: 2, attachmentsOmitted: false, attempt: { id: "req_1", textRevision: 2, kind: "turn" }, expiresAt: now - 50_000 },
    }));

    const restored = restoreComposerDrafts();
    expect(sessionStorage.getItem("kageha.composer.v1")).toBeNull();
    expect(restored.s_expired).toBeUndefined();
    expect(restored.s_future?.expiresAt).toBeLessThanOrEqual(now + DRAFT_TTL_MS + 1000);
    expect(restored.s_locked?.attempt?.id).toBe("req_1");
    expect(isComposerAttemptPersisted("s_locked", { id: "req_1", textRevision: 2, kind: "turn" })).toBe(true);
  });

  it("never evicts unresolved locks even when exceeding 50 ordinary drafts or 50 locks", () => {
    const now = Date.now();
    const drafts: Parameters<typeof persistComposerDrafts>[0] = {};
    for (let i = 0; i < MAX_ORDINARY_DRAFTS + 12; i += 1) {
      drafts[`lock_${i}`] = {
        text: `Locked ${i}`, attachments: [], uploads: 0, revision: 1,
        attempt: { id: `req_${i}`, textRevision: 1, kind: "turn" }, recoveryExpiresAt: now + 1000,
      };
    }
    for (let i = 0; i < MAX_ORDINARY_DRAFTS + 5; i += 1) {
      drafts[`extra_${i}`] = { text: `Ordinary ${i}`, attachments: [], uploads: 0, revision: 1, recoveryExpiresAt: now + 2000 + i };
    }
    drafts.healthy = { text: "Newest ordinary", attachments: [], uploads: 0, revision: 1 };

    expect(persistComposerDrafts(drafts)).toBe(true);
    const restored = restoreComposerDrafts();
    for (let i = 0; i < MAX_ORDINARY_DRAFTS + 12; i += 1) {
      expect(restored[`lock_${i}`]?.attempt?.id).toBe(`req_${i}`);
    }
    expect(restored.healthy?.text).toBe("Newest ordinary");
    expect(restored.extra_0).toBeUndefined();
  });

  it("omits oversized >100k text while keeping attempt locks and omits file attachments safely", () => {
    const oversized = "x".repeat(MAX_CHARS + 5);
    expect(persistComposerDrafts({
      s_big: { text: oversized, attachments: [{ path: "a.txt" }], uploads: 0, revision: 3, attempt: { id: "req_big", textRevision: 3, kind: "turn" } },
    })).toBe(true);
    const restored = restoreComposerDrafts();
    expect(restored.s_big?.text).toBe("");
    expect(restored.s_big?.textOmitted).toBe(true);
    expect(restored.s_big?.attachmentsOmitted).toBe(true);
    expect(restored.s_big?.attempt?.id).toBe("req_big");
  });

  it("preserves prior ordinary drafts and locks on quota errors instead of wiping storage", () => {
    expect(persistComposerDrafts({
      s_saved: { text: "Important saved draft", attachments: [], uploads: 0, revision: 1 },
    })).toBe(true);

    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("Quota exceeded", "QuotaExceededError");
    });
    expect(persistComposerDrafts({
      s_saved: { text: "Important saved draft", attachments: [], uploads: 0, revision: 1 },
      s_huge: { text: "Too big now", attachments: [], uploads: 0, revision: 2 },
    })).toBe(false);
    setItem.mockRestore();

    const afterQuota = restoreComposerDrafts();
    expect(afterQuota.s_saved?.text).toBe("Important saved draft");
  });

  it("never writes localStorage during draft saves and clears drafts via logout cookie or cross-tab broadcast", () => {
    const localSet = vi.spyOn(Storage.prototype, "setItem");
    persistComposerDrafts({ s1: { text: "Tab B draft", attachments: [], uploads: 0, revision: 1 } });
    for (const [key] of localSet.mock.calls) {
      expect(key).toBe(DRAFT_STORAGE_KEY);
    }
    expect(localStorage.getItem(LOGOUT_BROADCAST_KEY)).toBeNull();
    expect(hasNewLogoutBroadcast()).toBe(false);
    localSet.mockRestore();

    document.cookie = "kageha_logged_out=1; Path=/; SameSite=Strict";
    expect(consumeLogoutCookie()).toBe(true);
    expect(document.cookie).not.toContain("kageha_logged_out=1");
    expect(sessionStorage.getItem(DRAFT_STORAGE_KEY)).toBeNull();
    expect(localStorage.getItem(LOGOUT_BROADCAST_KEY)).toBeTruthy();
    // Consuming own broadcast is idempotent.
    expect(hasNewLogoutBroadcast()).toBe(false);

    // Simulated broadcast from another tab triggers cleanup once.
    localStorage.setItem(LOGOUT_BROADCAST_KEY, "other-tab-nonce");
    expect(hasNewLogoutBroadcast()).toBe(true);
    expect(hasNewLogoutBroadcast()).toBe(false);
    broadcastLogout();
  });

  it("wipes stale sessionStorage on fresh module load when logout occurred in another tab while closed (P2 #6)", () => {
    persistComposerDrafts({ s_stale: { text: "Pre-logout draft", attachments: [], uploads: 0, revision: 1 } });
    // Another tab consumed logout and wrote a newer broadcast marker after this tab stopped running.
    localStorage.setItem(LOGOUT_BROADCAST_KEY, "other-tab-after-close");
    sessionStorage.setItem(TAB_LOGOUT_SEEN_KEY, "older-marker");
    expect(restoreComposerDrafts()).toEqual({});
    expect(sessionStorage.getItem(DRAFT_STORAGE_KEY)).toBeNull();
    expect(sessionStorage.getItem(TAB_LOGOUT_SEEN_KEY)).toBe("other-tab-after-close");

    // Subsequent saves under the current logout epoch survive fresh restores.
    persistComposerDrafts({ s_fresh: { text: "Post-login draft", attachments: [], uploads: 0, revision: 1 } });
    expect(restoreComposerDrafts().s_fresh?.text).toBe("Post-login draft");
  });
});

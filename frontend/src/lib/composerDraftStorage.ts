export const DRAFT_STORAGE_KEY = "kageha.composer.v2";
export const LOGOUT_BROADCAST_KEY = "kageha.logout.v1";
export const TAB_LOGOUT_SEEN_KEY = "kageha.logout.seen.v1";
export const DRAFT_TTL_MS = 24 * 60 * 60 * 1000;
export const MAX_ORDINARY_DRAFTS = 50;
export const MAX_CHARS = 100_000;

export interface StoredAttempt {
  id: string;
  textRevision: number;
  kind: "turn" | "answer" | "steer";
}

export interface SavedDraft {
  text: string;
  textOmitted?: boolean;
  revision: number;
  attachmentsOmitted: boolean;
  attempt?: StoredAttempt;
  expiresAt: number;
}

export interface RecoverableDraft {
  text: string;
  attachments: readonly unknown[];
  uploads: number;
  attachmentsOmitted?: boolean;
  textOmitted?: boolean;
  revision?: number;
  attempt?: StoredAttempt;
  recoveryExpiresAt?: number;
}

function safeReadLogoutMarker(): string | null {
  try {
    return typeof localStorage !== "undefined" ? localStorage.getItem(LOGOUT_BROADCAST_KEY) : null;
  } catch {
    return null;
  }
}

function syncTabLogoutMarker(marker: string | null): void {
  try {
    if (marker) sessionStorage.setItem(TAB_LOGOUT_SEEN_KEY, marker);
    else sessionStorage.removeItem(TAB_LOGOUT_SEEN_KEY);
  } catch { /* ignore */ }
}

let lastSeenLogoutMarker: string | null = safeReadLogoutMarker();
let persistTimer: number | null = null;
let latestDrafts: Record<string, RecoverableDraft> | null = null;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function normalizeAttempt(raw: unknown): StoredAttempt | undefined {
  if (!isRecord(raw) || typeof raw.id !== "string" || !raw.id) return undefined;
  const kind = raw.kind === "answer" || raw.kind === "steer" || raw.kind === "turn" ? raw.kind : "turn";
  const textRevision = typeof raw.textRevision === "number" && Number.isFinite(raw.textRevision) ? raw.textRevision : 0;
  return { id: raw.id, textRevision, kind };
}

function readStored(now = Date.now()): Record<string, SavedDraft> {
  const raw = sessionStorage.getItem(DRAFT_STORAGE_KEY);
  if (!raw) return {};
  const parsed: unknown = JSON.parse(raw);
  if (!isRecord(parsed)) return {};
  const out: Record<string, SavedDraft> = {};
  for (const [key, entry] of Object.entries(parsed)) {
    if (key.length > 256 || !isRecord(entry)) continue;
    const attempt = normalizeAttempt(entry.attempt);
    const rawExpires = typeof entry.expiresAt === "number" && Number.isFinite(entry.expiresAt) ? entry.expiresAt : 0;
    const expiresAt = attempt ? (rawExpires || now + DRAFT_TTL_MS) : Math.min(rawExpires, now + DRAFT_TTL_MS);
    if (!attempt && expiresAt <= now) continue;
    const text = typeof entry.text === "string" && entry.text.length <= MAX_CHARS ? entry.text : "";
    const textOmitted = Boolean(entry.textOmitted) || (typeof entry.text === "string" && entry.text.length > MAX_CHARS);
    const attachmentsOmitted = Boolean(entry.attachmentsOmitted);
    if (!attempt && !text && !attachmentsOmitted && !textOmitted) continue;
    out[key] = {
      text,
      ...(textOmitted ? { textOmitted: true } : {}),
      revision: typeof entry.revision === "number" && Number.isFinite(entry.revision) ? entry.revision : 0,
      attachmentsOmitted,
      ...(attempt ? { attempt } : {}),
      expiresAt,
    };
  }
  return out;
}

export function restoreComposerDrafts(): Record<string, SavedDraft> {
  try {
    sessionStorage.removeItem("kageha.composer.v1");
    const globalMarker = safeReadLogoutMarker();
    const tabMarker = sessionStorage.getItem(TAB_LOGOUT_SEEN_KEY);
    if (globalMarker && tabMarker !== globalMarker) {
      sessionStorage.removeItem(DRAFT_STORAGE_KEY);
      lastSeenLogoutMarker = globalMarker;
      syncTabLogoutMarker(globalMarker);
      return {};
    }
    lastSeenLogoutMarker = globalMarker;
    syncTabLogoutMarker(globalMarker);
    const drafts = readStored();
    try {
      if (Object.keys(drafts).length) sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(drafts));
      else sessionStorage.removeItem(DRAFT_STORAGE_KEY);
    } catch { /* keep valid in-memory recovery if storage is read-only/full */ }
    return drafts;
  } catch {
    try { sessionStorage.removeItem(DRAFT_STORAGE_KEY); } catch { /* ignore */ }
    return {};
  }
}

function buildSavedEntries(drafts: Record<string, RecoverableDraft>, now: number): Record<string, SavedDraft> {
  let previous: Record<string, SavedDraft> = {};
  try { previous = readStored(now); } catch { /* ignore corrupt prior data */ }
  const locked: Array<[string, SavedDraft]> = [];
  const ordinary: Array<[string, SavedDraft]> = [];
  for (const [key, d] of Object.entries(drafts)) {
    if (key.length > 256) continue;
    const hasContent = Boolean(d.attempt) || Boolean(d.text) || d.attachments.length > 0 || d.uploads > 0 || Boolean(d.attachmentsOmitted);
    if (!hasContent) continue;
    if (!d.attempt && d.recoveryExpiresAt && d.recoveryExpiresAt <= now) continue;
    const oversized = d.text.length > MAX_CHARS;
    const text = oversized ? "" : d.text;
    const attachmentsOmitted = Boolean(d.attachments.length || d.uploads || d.attachmentsOmitted);
    const old = previous[key];
    const sameOrdinary = Boolean(old && !old.attempt && old.text === text && old.attachmentsOmitted === attachmentsOmitted && old.expiresAt > now);
    const expiresAt = d.recoveryExpiresAt || (sameOrdinary ? old!.expiresAt : now + DRAFT_TTL_MS);
    const saved: SavedDraft = {
      text,
      ...((oversized || d.textOmitted) ? { textOmitted: true } : {}),
      revision: d.revision ?? 0,
      attachmentsOmitted,
      ...(d.attempt ? { attempt: { id: d.attempt.id, textRevision: d.attempt.textRevision, kind: d.attempt.kind } } : {}),
      expiresAt,
    };
    if (saved.attempt) locked.push([key, saved]);
    else ordinary.push([key, saved]);
  }
  // Keep every unresolved lock; bound only ordinary drafts by newest expiry.
  ordinary.sort(([, a], [, b]) => b.expiresAt - a.expiresAt);
  return Object.fromEntries([...locked, ...ordinary.slice(0, MAX_ORDINARY_DRAFTS)]);
}

export function persistComposerDrafts(drafts: Record<string, RecoverableDraft>): boolean {
  if (persistTimer !== null) {
    window.clearTimeout(persistTimer);
    persistTimer = null;
  }
  latestDrafts = drafts;
  syncTabLogoutMarker(lastSeenLogoutMarker);
  const next = buildSavedEntries(drafts, Date.now());
  try {
    if (Object.keys(next).length) sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(next));
    else sessionStorage.removeItem(DRAFT_STORAGE_KEY);
    return true;
  } catch {
    let previous: Record<string, SavedDraft> = {};
    try { previous = readStored(); } catch { /* ignore */ }
    const locksOnly = Object.fromEntries(Object.entries(next).filter(([, d]) => Boolean(d.attempt)));
    const needsLockWrite = Object.entries(locksOnly).some(
      ([k, d]) => previous[k]?.attempt?.id !== d.attempt?.id || previous[k]?.text !== d.text,
    );
    if (needsLockWrite) {
      try {
        sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(locksOnly));
        return true;
      } catch {
        return false;
      }
    }
    return false;
  }
}

export function schedulePersistComposerDrafts(drafts: Record<string, RecoverableDraft>, onFailure?: () => void): void {
  latestDrafts = drafts;
  if (typeof window === "undefined") return;
  if (persistTimer !== null) window.clearTimeout(persistTimer);
  persistTimer = window.setTimeout(() => {
    persistTimer = null;
    if (latestDrafts && !persistComposerDrafts(latestDrafts)) onFailure?.();
  }, 200);
}

export function flushComposerDraftPersistence(): void {
  if (persistTimer !== null && latestDrafts) persistComposerDrafts(latestDrafts);
}

export function isComposerAttemptPersisted(sessionId: string | null, attempt: StoredAttempt): boolean {
  try {
    const saved = readStored()[sessionId ?? ""];
    return saved?.attempt?.id === attempt.id && saved.attempt.kind === attempt.kind;
  } catch {
    return false;
  }
}

export function clearComposerRecovery(): void {
  latestDrafts = null;
  if (persistTimer !== null) {
    window.clearTimeout(persistTimer);
    persistTimer = null;
  }
  try { sessionStorage.removeItem(DRAFT_STORAGE_KEY); } catch { /* ignore */ }
}

export function broadcastLogout(): void {
  clearComposerRecovery();
  const marker = `${Date.now()}:${Math.random().toString(36).slice(2, 8)}`;
  lastSeenLogoutMarker = marker;
  syncTabLogoutMarker(marker);
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(LOGOUT_BROADCAST_KEY, marker);
  } catch { /* storage blocked */ }
}

export function hasNewLogoutBroadcast(): boolean {
  const marker = safeReadLogoutMarker();
  if (!marker || marker === lastSeenLogoutMarker) return false;
  lastSeenLogoutMarker = marker;
  syncTabLogoutMarker(marker);
  return true;
}

export function consumeLogoutCookie(): boolean {
  if (typeof document === "undefined") return false;
  if (!/(?:^|;\s*)kageha_logged_out=1(?:;|$)/.test(document.cookie)) return false;
  document.cookie = "kageha_logged_out=; Path=/; Max-Age=0; SameSite=Strict";
  broadcastLogout();
  return true;
}

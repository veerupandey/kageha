export const DRAFT_STORAGE_KEY = "kageha.composer.v2";
const MAX_DRAFTS = 50;
const MAX_CHARS = 100_000;

export function clearComposerRecovery(): void {
  try { sessionStorage.removeItem(DRAFT_STORAGE_KEY); } catch { /* ignore */ }
}

export function consumeLogoutCookie(): boolean {
  if (typeof document === "undefined" || !/(?:^|;\s*)kageha_logged_out=1(?:;|$)/.test(document.cookie)) return false;
  document.cookie = "kageha_logged_out=; Path=/; Max-Age=0; SameSite=Strict";
  clearComposerRecovery();
  return true;
}

export function restoreComposerDrafts(): Record<string, string> {
  try {
    sessionStorage.removeItem("kageha.composer.v1");
    if (consumeLogoutCookie()) return {};
    const raw = sessionStorage.getItem(DRAFT_STORAGE_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, string> = {};
    for (const [key, entry] of Object.entries(parsed as Record<string, unknown>)) {
      const text = typeof entry === "string"
        ? entry
        : (entry && typeof entry === "object" && typeof (entry as { text?: unknown }).text === "string"
          ? (entry as { text: string }).text
          : "");
      if (key.length <= 256 && text && text.length <= MAX_CHARS) out[key] = text;
    }
    return out;
  } catch {
    clearComposerRecovery();
    return {};
  }
}

export function persistComposerDrafts(drafts: Record<string, { text: string; submitting?: boolean }>): void {
  try {
    const entries = Object.entries(drafts)
      .filter(([key, d]) => key.length <= 256 && !d.submitting && d.text && d.text.length <= MAX_CHARS)
      .slice(-MAX_DRAFTS)
      .map(([key, d]) => [key, d.text] as const);
    if (entries.length) sessionStorage.setItem(DRAFT_STORAGE_KEY, JSON.stringify(Object.fromEntries(entries)));
    else sessionStorage.removeItem(DRAFT_STORAGE_KEY);
  } catch { /* ignore storage errors */ }
}

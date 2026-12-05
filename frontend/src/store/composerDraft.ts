import type { RevisionSource } from "../api/types";

const KEY = "kageha.composerDraft";

export function loadComposerDraft(): string {
  try { return sessionStorage.getItem(KEY) || ""; }
  catch { return ""; }
}

export function saveComposerDraft(draft: string): void {
  try {
    if (draft) sessionStorage.setItem(KEY, draft);
    else sessionStorage.removeItem(KEY);
  } catch { /* Storage may be disabled or full; typing must still work. */ }
}

const REVISION_KEY = "kageha.revisionDrafts";

export function validRevisionSource(value: unknown): value is RevisionSource {
  const source = value as Partial<RevisionSource> | null;
  return Boolean(source && typeof source.title === "string" && typeof source.turnId === "string" &&
    /^[0-9a-f]{32}$/.test(source.turnId));
}

export function loadRevisionDrafts(): Record<string, RevisionSource> {
  try {
    const saved = JSON.parse(sessionStorage.getItem(REVISION_KEY) || "{}");
    return Object.fromEntries(Object.entries(saved).filter(
      (entry): entry is [string, RevisionSource] => validRevisionSource(entry[1]),
    ));
  } catch { return {}; }
}

export function saveRevisionDrafts(sources: Record<string, RevisionSource>): void {
  try { sessionStorage.setItem(REVISION_KEY, JSON.stringify(sources)); }
  catch { /* Keep the selected result in memory while the tab is open. */ }
}

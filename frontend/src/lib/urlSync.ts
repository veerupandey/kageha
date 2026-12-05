import type { MouseEvent } from "react";
import type { InboxTarget } from "./workInbox";

export const URL_STATE_EVENT = "kageha:url-state";

export interface UrlState {
  sessionId?: string | null;
  agentId?: string | null;
  surface?: "computer" | "browser" | null;
  view?: "inbox" | null;
  inboxTarget?: InboxTarget | null;
}

export function parseUrlState(location?: Location): UrlState {
  if (typeof window === "undefined" && !location) return {};
  const loc = location || window.location;
  const search = new URLSearchParams(loc.search);
  const querySession = search.get("session") || search.get("s") || search.get("thread");
  const pathSession = loc.pathname.startsWith("/c/") ? decodeURIComponent(loc.pathname.slice(3)) : null;
  const sessionId = querySession || pathSession || null;
  const agentId = search.get("agent") || null;
  const rawSurface = search.get("surface");
  const surface = rawSurface === "computer" || rawSurface === "browser" ? rawSurface : undefined;
  const view = search.get("view") === "inbox" ? "inbox" : undefined;
  const kind = search.get("focus");
  const turn = search.get("turn");
  const id = search.get("workItem");
  const inboxTarget = sessionId && !view && turn && id &&
    (kind === "approval" || kind === "question" || kind === "browser" || kind === "result")
    ? { kind, turn, id } as InboxTarget : undefined;
  return { sessionId, agentId, ...(surface ? { surface } : {}), ...(view ? { view } : {}), ...(inboxTarget ? { inboxTarget } : {}) };
}

export function updateUrl(state: UrlState, options: { replace?: boolean } = {}): void {
  if (typeof window === "undefined" || !window.history) return;
  try {
    const current = new URL(window.location.href);
    const changedSession = state.sessionId === null ||
      (state.sessionId !== undefined && state.sessionId !== parseUrlState().sessionId);
    if (state.sessionId !== undefined) {
      if (state.sessionId) {
        current.searchParams.set("session", state.sessionId);
      } else {
        current.searchParams.delete("session");
        current.searchParams.delete("s");
        current.searchParams.delete("thread");
        if (current.pathname.startsWith("/c/")) {
          current.pathname = "/";
        }
      }
    }
    if (state.agentId !== undefined) {
      if (state.agentId) {
        current.searchParams.set("agent", state.agentId);
      } else {
        current.searchParams.delete("agent");
      }
    }
    if (state.surface !== undefined) {
      if (state.surface) current.searchParams.set("surface", state.surface);
      else current.searchParams.delete("surface");
    }
    const view = state.view !== undefined ? state.view : changedSession ? null : undefined;
    if (view === "inbox") current.searchParams.set("view", view);
    else if (view === null) current.searchParams.delete("view");
    const focus = state.inboxTarget !== undefined ? state.inboxTarget : changedSession ? null : undefined;
    if (focus) {
      current.searchParams.set("focus", focus.kind);
      current.searchParams.set("turn", focus.turn);
      current.searchParams.set("workItem", focus.id);
    } else if (focus === null) {
      for (const key of ["focus", "turn", "workItem"]) current.searchParams.delete(key);
    }
    const newRelativeUrl = current.pathname + (current.search ? current.search : "");
    const currentRelativeUrl = window.location.pathname + window.location.search;
    if (newRelativeUrl === currentRelativeUrl) return;

    if (options.replace) {
      window.history.replaceState({ ...window.history.state, ...state }, "", newRelativeUrl);
    } else {
      window.history.pushState({ ...window.history.state, ...state }, "", newRelativeUrl);
    }
    window.dispatchEvent(new Event(URL_STATE_EVENT));
  } catch {
    // Ignore history API errors in restricted sandbox or test environments
  }
}

export function appWorkspacePath() {
  return window.location.pathname === "/workspace" || window.location.pathname.startsWith("/workspace/") ? "/workspace" : "/";
}

/** An ordinary link for new tabs and reloads, with in-place navigation for a primary click. */
export function followWorkLink(event: MouseEvent<HTMLAnchorElement>) {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const href = event.currentTarget.href;
  if (href === window.location.href) {
    event.preventDefault();
    return;
  }
  try {
    window.history.pushState(null, "", href);
  } catch { return; }
  event.preventDefault();
  window.dispatchEvent(new PopStateEvent("popstate"));
}

/** A URL changes presentation only; it never grants control or starts work. */
export function applyUrlSurface(state: UrlState, store: {
  sessionId: string | null;
  pinLiveSurface: (surface: "computer" | "browser") => void;
  setPrefs?: (patch: {rightPanelCollapsed: boolean}) => void;
}): boolean {
  if (!state.surface || state.inboxTarget || !state.sessionId || store.sessionId !== state.sessionId) return false;
  store.pinLiveSurface(state.surface);
  store.setPrefs?.({rightPanelCollapsed: false});
  return true;
}

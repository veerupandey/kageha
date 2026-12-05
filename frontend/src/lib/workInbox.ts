export type InboxAttentionKind = "browser" | "question" | "approval";

type InboxEntry = { id: string; session: string; turn?: string; title: string };

export type InboxAttention = InboxEntry & { kind: InboxAttentionKind; detail: string };
export type InboxFile = { path: string; sha256: string | null; href?: string };
export type InboxResult = InboxEntry & {
  files: InboxFile[];
  channel: string | null;
  delivery: string | null;
};

export type InboxSnapshot = { attention: InboxAttention[]; results: InboxResult[]; phone_available: boolean };
export type InboxTarget = { kind: InboxAttentionKind | "result"; id: string; turn: string };

const channelNames: Record<string, string> = { email: "Gmail", imessage: "iMessage", whatsapp: "WhatsApp", sms: "SMS" };
const deliveryNames: Record<string, string> = {
  waiting: "Waiting to send", pending: "Delivery pending", pending_review: "Send needs review",
  sent: "Sent", delivered: "Delivered", partial: "Partially sent",
  uncertain: "Delivery unknown", failed: "Delivery failed",
};

export function inboxDeliveryLabel(channel: string | null | undefined, state: string | null | undefined) {
  const name = channel ? channelNames[channel] : undefined;
  const status = state ? deliveryNames[state] : undefined;
  return name && status ? `${name} · ${status}` : null;
}

export function inboxFileLink(session: string, { path, sha256, href }: InboxFile, personal = false) {
  if (!sha256 || !/^[a-f0-9]{64}$/i.test(sha256)) return null;
  if (href && /^\/api\/personal\/files\/[a-zA-Z0-9_.-]+$/.test(href)) return personal ? href : null;
  if (!/^(workspace\/outputs|artifacts)\//.test(path) ||
      path.includes("\\") || path.split("/").some(segment => !segment || segment.startsWith("."))) return null;
  return `/api/sessions/${encodeURIComponent(session)}/files/${path.split("/").map(encodeURIComponent).join("/")}?sha256=${encodeURIComponent(sha256)}`;
}

export function inboxTaskLink(entry: InboxAttention | InboxResult, base: string) {
  const params = new URLSearchParams({ session: entry.session });
  const kind = "kind" in entry ? entry.kind : "result";
  if (entry.turn) {
    params.set("workItem", entry.id);
    params.set("turn", entry.turn);
    params.set("focus", kind);
  } else if (kind === "browser") {
    params.set("surface", "browser");
  }
  return `${base}?${params}`;
}

export class InboxAccessError extends Error {}

export async function readWorkInbox(signal: AbortSignal): Promise<InboxSnapshot> {
  const response = await fetch("/api/work-inbox", {
    credentials: "same-origin", cache: "no-store", redirect: "manual", signal,
  });
  if (response.status === 401 || response.status === 403 || response.type === "opaqueredirect" ||
      (response.status >= 300 && response.status < 400)) throw new InboxAccessError("Work inbox access expired");
  if (!response.ok) throw new Error("Work inbox unavailable");
  const value = await response.json();
  if (!Array.isArray(value?.attention) || !Array.isArray(value?.results) || typeof value.phone_available !== "boolean") {
    throw new Error("Work inbox response was incomplete");
  }
  return value;
}

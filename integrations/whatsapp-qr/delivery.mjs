import { createHash } from "node:crypto";

export function deliveryMessageId(queueId, part) {
  return `3EB0${createHash("sha256").update(`${queueId}:${part}`).digest("hex").slice(0, 18).toUpperCase()}`;
}

const relay = (sock, jid, message, messageId) => sock.relayMessage(jid, message, { messageId });

export async function relayWithAcknowledgement(sock, jid, message, messageId) {
  const acknowledgement = sock.waitForMessage(messageId, 15000).catch(() => undefined);
  try {
    await relay(sock, jid, message, messageId);
  } catch (error) {
    throw Object.assign(Error("WhatsApp relay failed before confirmation"), { stage: "relay", cause: error });
  }
  const response = await acknowledgement;
  if (response?.tag !== "ack" || response.attrs?.class !== "message" || response.attrs.id !== messageId) {
    throw Object.assign(Error("WhatsApp did not confirm the send"), { stage: response ? "unexpected_ack" : "no_ack" });
  }
  if (response.attrs.error) throw Object.assign(Error("WhatsApp rejected the send"), {rejected:true, stage:"rejected"});
}

/** Persist the actual protocol body before relay; replay uses the same ID. */
export class ReliableSender {
  constructor(store, generate, relayMessage = relay) {
    this.store = store;
    this.generate = generate;
    this.relay = relayMessage;
    this.pending = new Map();
  }
  async send(sock, jid, payload, queueId, part) {
    const id = deliveryMessageId(queueId, part);
    const key = { remoteJid: jid, id };
    const existing = this.pending.get(id);
    if (existing) return existing;
    const work = this._send(sock, jid, payload, key);
    this.pending.set(id, work);
    try { return await work; } finally { this.pending.delete(id); }
  }
  async _send(sock, jid, payload, key) {
    const saved = this.store.entry(key);
    if (saved?.accepted) return { key, message: saved.message };
    const full = saved ? { key, message: saved.message } : await this.generate(sock, jid, payload, key.id);
    this.store.put(full.key, full.message, { accepted: false });
    await this.relay(sock, jid, full.message, key.id);
    this.store.put(full.key, full.message, { accepted: true });
    return full;
  }
}

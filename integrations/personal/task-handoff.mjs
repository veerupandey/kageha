import { atomic, notice } from "./assistant.mjs";
import { deliveryBinding, protectScheduledOutput } from "./scheduled-jobs.mjs";

const channels = {imessage:"iMessage", whatsapp:"WhatsApp"};
const handoffId = /^kageha-handoff-[a-f0-9]{32}$/;
const identifier = /^[a-zA-Z0-9_-]{1,128}$/;
const unavailable = "Open the private Kageha link to see the current task.";
const reject = (message, status) => Object.assign(Error(message), {status});

function webOrigin(cfg) {
  try {
    const url = new URL(cfg.hosted?.origin || cfg.scheduledFilesOrigin);
    if (url.protocol !== "https:" || url.username || url.password || url.search ||
        url.hash || url.pathname !== "/") return null;
    return url.origin + (cfg.hosted ? "/workspace/" : "/");
  } catch {
    return null;
  }
}

export function taskLink(cfg, session, target) {
  const origin = webOrigin(cfg);
  if (!origin || !identifier.test(session || "") || !identifier.test(target?.turn || "")) return null;
  const url = new URL(origin);
  url.searchParams.set("session",session);
  if (target.kind !== "task") {
    const item = target.kind === "question" ? target.item : target.turn;
    if (!identifier.test(item || "") || !["question","result"].includes(target.kind)) return null;
    url.searchParams.set("turn",target.turn);
    url.searchParams.set("workItem",item);
    url.searchParams.set("focus",target.kind);
  }
  return url.href;
}

function phoneTail(value) {
  const digits = String(value || "").split(/[@:]/,1)[0].replace(/\D/g,"");
  return digits.length >= 4 ? "•••• " + digits.slice(-4) : "";
}

export function taskHandoff(db, cfg, ownerApi) {
  db.exec(`CREATE TABLE IF NOT EXISTS personal_task_handoffs(
    id TEXT PRIMARY KEY, channel TEXT NOT NULL, binding TEXT NOT NULL, link TEXT NOT NULL
  );`);
  db.exec(`CREATE TABLE IF NOT EXISTS personal_task_handoff_inbound(
    id TEXT PRIMARY KEY, payload TEXT NOT NULL, retry INTEGER NOT NULL DEFAULT 0
  );`);
  const inFlight = new Set();
  const pending = db.prepare("SELECT id,payload FROM personal_task_handoff_inbound WHERE id=?");
  const remove = db.prepare("DELETE FROM personal_task_handoff_inbound WHERE id=?");
  const find = db.prepare("SELECT * FROM personal_task_handoffs WHERE id=?");
  const register = db.prepare("INSERT OR IGNORE INTO personal_task_handoffs VALUES (?,?,?,?)");
  const outbox = db.prepare("SELECT channel,text,state,receipt FROM outbox WHERE id=?");
  const quoted = db.prepare(`SELECT h.id,h.binding FROM personal_task_handoffs h
    JOIN outbox o ON o.id=h.id AND o.channel=h.channel
    WHERE h.channel=? AND o.receipt=? LIMIT 2`);
  function destination(channel) {
    const linked = channel === "whatsapp" && cfg.whatsappSelfChat;
    if (!(channel === "imessage" && cfg.hosted) && !linked) return null;
    const binding = deliveryBinding(db,cfg,channel);
    if (!binding) return null;
    const label = channels[channel];
    const account = linked ? db.prepare("SELECT value FROM meta WHERE id='whatsapp-owner'").get()?.value : cfg.ownerPhone;
    const tail = phoneTail(account);
    return {channel,binding,label,detail:linked ? ["Message yourself",tail].filter(Boolean).join(" · ") : tail || "Paired private line"};
  }
  function deliveryReceipt(row, binding) {
    const state = ["delivered","read"].includes(row?.state) ? "delivered"
      : ["sent","uncertain","failed"].includes(row?.state) ? row.state
      : row?.state === "cancelled" ? "failed" : "pending";
    const parent = ["sent","delivered"].includes(state) ? row.receipt : null;
    return {state,conversation:parent ? binding : null,parent};
  }
  function track(data) {
    if (data.op === "destinations") return {
      origin:webOrigin(cfg),
      destinations:Object.keys(channels).map(destination).filter(Boolean),
    };
    if (data.op !== "track" || !handoffId.test(data.id || ""))
      throw reject("Invalid handoff",400);
    const dest = destination(data.channel);
    if (!dest || dest.binding !== data.binding) throw reject("The private destination changed",409);
    const link = taskLink(cfg,data.session,data.target);
    if (!link || link !== data.link) throw reject("The workspace link changed",409);
    return atomic(db, () => {
      register.run(data.id,data.channel,data.binding,link);
      const original = find.get(data.id);
      if (original.channel !== data.channel || original.binding !== data.binding || original.link !== link)
        throw reject("The handoff already belongs to another destination",409);
      const existing = outbox.get(data.id);
      if (existing) return deliveryReceipt(existing,data.binding);
      if (data.follow_up && data.target.kind !== "task") {
        const task = db.prepare("SELECT id,state FROM tasks WHERE session=? AND turn=? AND channel=? ORDER BY id DESC LIMIT 1")
          .get(data.session,data.target.turn,data.channel);
        if (task) {
          const nativeId = data.target.kind === "result" ? "result:" + task.id : "decision:" + task.id + ":" + data.target.item;
          const native = outbox.get(nativeId);
          if (native?.channel === data.channel && native.text.includes(link)) return deliveryReceipt(native,data.binding);
          if (!native && ["queued","working","waiting"].includes(task.state)) return deliveryReceipt(null,data.binding);
        }
      }
      const heading = !data.follow_up ? "" : data.target.kind === "result" ? "The result is ready in Kageha.\n\n"
        : data.target.kind === "question" ? "Kageha has another question.\n\n" : "The task needs your review in Kageha.\n\n";
      const prompt = data.target.kind === "question" ? "\n\nReply to this message to answer the waiting question."
        : data.target.kind === "result" ? "\n\nReply to this message to request a revision of this result." : "";
      notice(db,data.id,data.channel,heading + "Open your private Kageha task:\n" + link + prompt);
      protectScheduledOutput(db,data.id,data.binding);
      return deliveryReceipt(outbox.get(data.id),data.binding);
    });
  }

  async function reply({channel,id,text,quotedReceipt,document,documents,files}, suspended = false) {
    if (typeof quotedReceipt !== "string" || !quotedReceipt || quotedReceipt.length > 256) return null;
    const matches = quoted.all(channel,quotedReceipt);
    if (!matches.length) return null;
    const [tracked] = matches;
    if (matches.length !== 1 || suspended || destination(channel)?.binding !== tracked.binding) return unavailable;
    const key = "handoff-reply:" + id;
    const existing = db.prepare("SELECT text FROM outbox WHERE id=?").get(key);
    if (existing) return existing.text;
    const payload = {
      handoff:tracked.id,channel,binding:tracked.binding,conversation:tracked.binding,
      parent:quotedReceipt,message:id,text:document || documents?.length || files?.length ? "" : String(text || "").slice(0,4097),
    };
    db.prepare("INSERT OR IGNORE INTO personal_task_handoff_inbound(id,payload) VALUES (?,?)")
      .run(key,JSON.stringify(payload));
    return await submit(pending.get(key),suspended) ?? "I’ll check the original Kageha task.";
  }

  async function submit(row,suspended) {
    if (!row || inFlight.has(row.id)) return null;
    const payload = JSON.parse(row.payload);
    if (suspended || destination(payload.channel)?.binding !== payload.binding) {
      remove.run(row.id);
      return unavailable;
    }
    inFlight.add(row.id);
    try {
      const response = await ownerApi("/api/internal/handoff-replies",payload,"POST",AbortSignal.timeout(3000));
      const answer = response.reply || unavailable;
      atomic(db,()=>{
        if (destination(payload.channel)?.binding === payload.binding) {
          notice(db,row.id,payload.channel,answer);
          protectScheduledOutput(db,row.id,payload.binding);
        }
        remove.run(row.id);
      });
      return answer;
    } catch (error) {
      if ([400,403,409].includes(error?.status)) {
        remove.run(row.id);
        return unavailable;
      }
      db.prepare("UPDATE personal_task_handoff_inbound SET retry=? WHERE id=?")
        .run(Date.now()+3000,row.id);
      return null;
    } finally {
      inFlight.delete(row.id);
    }
  }
  async function flush(suspended) {
    if (inFlight.size) return;
    const row = db.prepare("SELECT id,payload FROM personal_task_handoff_inbound WHERE retry<=? ORDER BY rowid LIMIT 1").get(Date.now());
    await submit(row,suspended);
  }
  function canDispatch(id,channel,owner) {
    const dest = destination(channel);
    if (!dest || (channel === "whatsapp" && owner !== db.prepare("SELECT value FROM meta WHERE id='whatsapp-owner'").get()?.value)) return false;
    const saved = db.prepare("SELECT binding FROM personal_scheduled_outbox WHERE id=?").get(id);
    return saved?.binding === dest.binding;
  }
  return {track,reply,canDispatch,flush};
}

export function isTaskHandoffDelivery(id) {
  return handoffId.test(id) || id.startsWith("handoff-reply:");
}

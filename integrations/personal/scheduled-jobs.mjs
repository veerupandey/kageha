import { createHash, createHmac } from "node:crypto";
import { atomic, notice } from "./assistant.mjs";
import { ownerFileLink, queueResults } from "./results.mjs";

export function scheduledRequest(request) {
  return /^scheduled-[0-9a-f]{32}$/.test(request ?? "");
}

function filesOrigin(cfg) {
  const origin = cfg.hosted?.origin || cfg.scheduledFilesOrigin;
  if (typeof origin !== "string") return null;
  try {
    const url = new URL(origin);
    return url.protocol === "https:" && url.origin === origin ? origin : null;
  } catch {
    return null;
  }
}

export function deliveryBinding(db, cfg, channel = "imessage") {
  if (!cfg.toolToken) return null;
  let owner;
  if (channel === "imessage") {
    owner = cfg.hosted
      ? cfg.ownerPhone && ["hosted", cfg.ownerPhone, cfg.hosted.origin, cfg.hosted.token]
      : cfg.macOwner && cfg.bridgeToken && ["bridge", cfg.macOwner, cfg.bridgeToken];
  } else if (channel === "whatsapp" && cfg.whatsappSelfChat) {
    const account = db.prepare("SELECT value FROM meta WHERE id='whatsapp-owner'").get()?.value;
    owner = account && ["whatsapp-linked", account];
  } else if (["whatsapp", "sms"].includes(channel) && cfg.sid && cfg.auth && cfg.ownerPhone) {
    const sender = channel === "whatsapp" ? cfg.wa : cfg.number;
    owner = sender && ["carrier", channel, cfg.sid, sender, cfg.ownerPhone, filesOrigin(cfg)];
  }
  return owner ? createHmac("sha256", cfg.toolToken).update(JSON.stringify(owner)).digest("hex") : null;
}

const deliveryName = {imessage:"iMessage",whatsapp:"WhatsApp",sms:"SMS",chat:"Kageha chat",email:"Email"};

export function queueScheduledCapture(db, task, files, prefix, cfg) {
  if (task.channel === "imessage" || (task.channel === "whatsapp" && cfg.whatsappSelfChat)) {
    queueResults(db, task.id, task.channel, files, prefix, cfg, notice);
    return;
  }
  const origin = filesOrigin(cfg);
  if (!origin) throw Error("A private HTTPS file origin is required for this channel");
  for (const file of files) {
    const resultId = task.id + ":" + file.ref;
    let url;
    if (cfg.hosted) {
      db.prepare("INSERT OR IGNORE INTO result_bytes VALUES (?,?)").run(file.hash,file.bytes);
      db.prepare("INSERT OR IGNORE INTO result_files VALUES (?,?,?,?,?,NULL)")
        .run(resultId,task.id,file.name,file.mime,file.hash);
      url = origin + "/api/personal/files/" + ownerFileLink(resultId,cfg.hosted.token);
    } else {
      const route = "/api/sessions/" + encodeURIComponent(task.session) + "/files/" +
        file.ref.split("/").map(encodeURIComponent).join("/");
      url = origin + "/login?next=" + encodeURIComponent(route);
    }
    notice(db,prefix+":"+file.ref,task.channel,"Open screenshot in Kageha:\n"+url);
  }
}

export function initScheduledJobs(db, cfg) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS personal_scheduled_jobs(task INTEGER PRIMARY KEY, binding TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_scheduled_routes(task INTEGER PRIMARY KEY, host TEXT NOT NULL,
      origin TEXT NOT NULL, late INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS personal_scheduled_outbox(id TEXT PRIMARY KEY, binding TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS personal_scheduled_commands(id TEXT PRIMARY KEY, args TEXT NOT NULL);
  `);
  if (!db.prepare("PRAGMA table_info(personal_scheduled_commands)").all().some(column=>column.name === "retry")) {
    db.exec("ALTER TABLE personal_scheduled_commands ADD COLUMN retry INTEGER NOT NULL DEFAULT 0");
  }
  for (const channel of ["imessage","whatsapp","sms"]) {
    db.prepare(`UPDATE outbox SET state='cancelled' WHERE channel=? AND state IN ('pending','scheduled','redeliver') AND id IN (
      SELECT id FROM personal_scheduled_outbox WHERE binding<>?)`).run(channel,deliveryBinding(db,cfg,channel) ?? "");
  }
}

export function scheduledTaskBinding(db, cfg, task) {
  const saved = db.prepare(`SELECT j.binding,t.channel FROM personal_scheduled_jobs j
    JOIN tasks t ON t.id=j.task WHERE j.task=?`).get(task);
  return saved && saved.binding === deliveryBinding(db,cfg,saved.channel) ? saved.binding : null;
}

// The native scheduler allows 30 minutes to recover a missed start. Leave
// already-finished legacy results outside that window in their private workspace.
const recoveryWindow = 30 * 60 * 1000;
const finishedRun = new Set(["completed","failed","cancelled","unverified"]);
const routePending = message => Object.assign(Error(message), {code:"SCHEDULE_ROUTE_PENDING"});

export function alternateScheduledWorkspaces(cfg, shared, workspace, email) {
  return [
    {host:"shared",origin:cfg.agentBackend,api:shared},
    {host:"workspace",origin:cfg.messagingWorkspace?.origin,api:workspace},
    {host:"email",origin:cfg.emailCommandWorkspace?.origin,api:email},
  ].filter(({api,origin})=>api && origin);
}

function configuredScheduleTargets(cfg, primary, alternatives) {
  return [{host:"personal",origin:cfg.backend,api:primary},...alternatives].map(target=>({
    ...target,origin:target.origin ? new URL(target.origin).origin : "personal",
  }));
}

function distinctScheduleTargets(targets) {
  return targets.filter((target,index)=>targets.findIndex(other=>other.origin === target.origin) === index);
}

export function scheduledWorkspaceRouter(db, cfg, personal, shared, workspace, email) {
  const targets = configuredScheduleTargets(cfg,personal,alternateScheduledWorkspaces(cfg,shared,workspace,email));
  const unique = distinctScheduleTargets(targets);
  return async task => {
    const owner = scheduledTaskBinding(db,cfg,task.id);
    if (!owner || task.session !== task.request || task.turn !==
        createHash("sha256").update(task.session+":"+task.request).digest("hex").slice(0,32)) {
      throw rejected("The scheduled run no longer matches the paired account",403);
    }
    const receiptPath = "/api/sessions/" + encodeURIComponent(task.session) + "/requests/" + encodeURIComponent(task.request);
    async function check(target) {
      try {
        const {receipt,turn} = await target.api(receiptPath);
        if (receipt?.turn_id === task.turn && turn?.turn_id === task.turn) return {target,turn};
      } catch (error) {
        if (error.status === 404) return {absent:true};
      }
      return {};
    }
    const find = db.prepare("SELECT host,origin FROM personal_scheduled_routes WHERE task=?");
    const saved = find.get(task.id);
    if (saved) {
      const pinned = targets.find(target=>target.host === saved.host && target.origin === saved.origin);
      if (pinned && (await check(pinned)).target) return pinned.api;
      throw routePending("I’m waiting to verify this run in its saved workspace.");
    }
    const observations = await Promise.all(unique.map(check));
    const matches = observations.filter(item=>item.target);
    if (matches.length > 1) throw routePending("I found this scheduled run in more than one workspace and can’t verify its delivery.");
    const match = matches[0];
    if (!match || observations.some(item=>!item.target && !item.absent))
      throw routePending("I’m waiting to verify which workspace ran this schedule.");
    const {host,origin,api} = match.target;
    const late = finishedRun.has(match.turn.phase) && Number.isSafeInteger(task.created) &&
      task.created + recoveryWindow <= Date.now();
    atomic(db,()=>{
      const current = db.prepare("SELECT request,session,turn FROM tasks WHERE id=?").get(task.id);
      if (scheduledTaskBinding(db,cfg,task.id) !== owner || current?.request !== task.request ||
          current.session !== task.session || current.turn !== task.turn) {
        throw rejected("The scheduled run no longer matches the paired account",403);
      }
      db.prepare("INSERT OR IGNORE INTO personal_scheduled_routes VALUES(?,?,?,?)").run(task.id,host,origin,Number(late));
      const route = find.get(task.id);
      if (route.host !== host || route.origin !== origin)
        throw routePending("I’m waiting to verify this run in its saved workspace.");
    });
    return api;
  };
}

export function protectScheduledOutput(db, prefix, owner) {
  db.prepare(`INSERT OR IGNORE INTO personal_scheduled_outbox(id,binding)
    SELECT id,? FROM outbox WHERE id=? OR id GLOB ?`).run(owner, prefix, prefix + ":*");
}

export function deliveryRows(db, prefixes) {
  return prefixes.flatMap(prefix => db.prepare(
    "SELECT state FROM outbox WHERE id=? OR id GLOB ?"
  ).all(prefix, prefix + ":*"));
}

function delivery(db, prefixes, fallback = "pending") {
  const rows = deliveryRows(db, prefixes);
  if (!rows.length) return fallback;
  if (rows.some(row => row.state === "failed" || row.state === "cancelled")) return "failed";
  if (rows.some(row => row.state === "uncertain")) return "uncertain";
  if (rows.every(row => ["delivered", "read"].includes(row.state))) return "delivered";
  if (rows.every(row => ["sent", "delivered", "read"].includes(row.state))) return "sent";
  return "pending";
}

function rejected(message, status) {
  return Object.assign(Error(message), {status});
}

function scheduledDelivery(db, task) {
  const fallback = ["queued", "working", "waiting"].includes(task.state) ? "pending" : "failed";
  return delivery(db, ["result:" + task.id, "file:" + task.id, "failure:" + task.id], fallback);
}

function scheduledReceipts(db, cfg, runs) {
  if (!Array.isArray(runs) || runs.length > 50) throw rejected("Invalid scheduled runs", 400);
  const owner = deliveryBinding(db, cfg, "imessage");
  if (!owner) throw rejected("Connect iMessage in Kageha Personal first", 409);
  const find = db.prepare(`SELECT t.id,t.state FROM tasks t
    JOIN personal_scheduled_jobs j ON j.task=t.id
    WHERE t.request=? AND t.session=? AND t.turn=? AND t.channel='imessage' AND j.binding=?`);
  const report = cfg.hosted && db.prepare(`SELECT f.id,f.hash
    FROM result_files f JOIN result_bytes b ON b.hash=f.hash
    WHERE f.task=? AND f.mime='application/pdf' AND length(CAST(f.id AS BLOB))<=180
    ORDER BY f.id LIMIT 1`);
  const deliveries = {};
  const reports = {};
  for (const run of runs) {
    if (run?.binding !== owner || !scheduledRequest(run.session)
      || typeof run.turn !== "string" || !/^[0-9a-f]{32}$/.test(run.turn)) continue;
    const task = find.get(run.session, run.session, run.turn, owner);
    if (!task) continue;
    deliveries[run.turn] = scheduledDelivery(db, task);
    const file = report && report.get(task.id);
    const path = file?.id.slice(String(task.id).length + 1);
    if (path?.startsWith("workspace/outputs/") || path?.startsWith("artifacts/")) {
      reports[run.turn] = {path, sha256:file.hash, href:"/api/personal/files/" + ownerFileLink(file.id,cfg.hosted.token)};
    }
  }
  return {deliveries, reports};
}

// Only the authenticated private backend can publish a due run to the paired
// account. The selected transport claims and acknowledges its outbox.
export function scheduledJob(db, cfg, data) {
  if (data.op === "receipts") return scheduledReceipts(db, cfg, data.runs);
  const channel = data.channel ?? "imessage";
  const owner = deliveryBinding(db,cfg,channel);
  if (!owner) throw rejected("Connect " + (deliveryName[channel] ?? "the requested channel") + " in Kageha Personal first", 409);
  if (data.op === "binding") {
    if (data.capture === true && channel !== "imessage" && !(channel === "whatsapp" && cfg.whatsappSelfChat) && !filesOrigin(cfg)) {
      throw rejected("Configure the private HTTPS Kageha file origin to deliver screenshots on this channel",409);
    }
    return {binding: owner};
  }
  if (data.binding !== owner) throw rejected("The paired delivery account changed", 409);
  const {op, session, request, turn, name} = data;
  if (!["track", "missed"].includes(op) || !scheduledRequest(session) || request !== session ||
      turn !== createHash("sha256").update(session + ":" + request).digest("hex").slice(0, 32) ||
      typeof name !== "string" || !name.trim() || Buffer.byteLength(name) > 120) {
    throw rejected("Invalid scheduled run", 400);
  }
  return atomic(db, () => {
    if (op === "missed") {
      const id = "scheduled-missed:" + turn;
      const reason = typeof data.reason === "string" ? data.reason.slice(0, 250) : "The retry window expired.";
      notice(db, id, channel, `I missed the scheduled run for “${name}”. ${reason}`);
      protectScheduledOutput(db, id, owner);
      return {delivery: delivery(db, [id])};
    }
    let task = db.prepare("SELECT id,session,turn,channel,state FROM tasks WHERE request=?").get(request);
    if (!task) {
      const created = db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state)
        VALUES(?,?,?,?,?,'working')`).run(request, name, channel, session, turn);
      db.prepare("INSERT INTO personal_scheduled_jobs VALUES (?,?)").run(created.lastInsertRowid,owner);
      task = {id:created.lastInsertRowid,session,turn,channel,state:"working"};
    } else if (task.session !== session || task.turn !== turn || task.channel !== channel ||
        scheduledTaskBinding(db,cfg,task.id) !== owner) {
      throw rejected("Scheduled run does not match the paired account", 409);
    }
    return {delivery: scheduledDelivery(db, task)};
  });
}

function commandFor(text) {
  if (/^\s*(?:\/scheduled-jobs|(?:list|show) (?:my )?scheduled jobs)[.!]?\s*$/i.test(text)) {
    return {op:"list"};
  }
  const change = /^\s*reschedule (?:the )?scheduled job (.+?) to (\d{2}:[0-5]\d)[.!]?\s*$/i.exec(text);
  if (change && Number(change[2].slice(0, 2)) < 24) return {op:"update", ...scheduleTarget(change[1]), time:change[2]};
  const manage = /^\s*(show|cancel) (?:the )?scheduled job (.+?)[.!]?\s*$/i.exec(text);
  if (manage) return {op:manage[1].toLowerCase() === "show" ? "status" : "cancel", ...scheduleTarget(manage[2])};
  return null;
}

const workspaceName = {personal:"Personal workspace",shared:"Main workspace",workspace:"Messaging workspace",email:"Email workspace"};
const workspaceSelector = {personal:"personal",main:"shared",messaging:"workspace",email:"email"};

function scheduleTarget(target) {
  const selected = /^(.+?)\s+in (personal|main|messaging|email) workspace$/i.exec(target);
  return selected ? {target:selected[1].trim(),host:workspaceSelector[selected[2].toLowerCase()]} : {target:target.trim()};
}

function summary(job, host) {
  const next = job.next_run && new Intl.DateTimeFormat("en", {
    dateStyle:"medium", timeStyle:"short", timeZone:job.timing.timezone,
  }).format(new Date(job.next_run));
  return job.name + " (" + job.id + ")" + (host ? " · " + workspaceName[host] : "") +
    (next ? "\nNext run " + next + " · " + job.timing.timezone + " · " + (deliveryName[job.delivery] ?? job.delivery) : "\nNo upcoming runs.");
}

function storeScheduleReply(db, cfg, key, binding, input, reply) {
  return atomic(db, () => {
    if (binding !== deliveryBinding(db,cfg)) return "The paired iMessage account changed.";
    db.prepare("INSERT OR IGNORE INTO inbox VALUES (?, 'imessage', ?, ?)").run(input.id,input.text,reply);
    const result = db.prepare("SELECT text,reply FROM inbox WHERE id=? AND channel='imessage'").get(input.id);
    if (result?.text !== input.text) return "The schedule request no longer matches this message.";
    notice(db,key,"imessage",result.reply);
    protectScheduledOutput(db,key,binding);
    return result.reply;
  });
}

const checkingSchedule = "I’m checking whether that schedule request went through.";
const scheduleChanged = "That schedule changed. Text “list scheduled jobs” and check its current details.";
const scheduleUnconfirmed = "I couldn’t confirm that request in its original workspace. Check the schedule’s current status before trying again.";

async function applyScheduleCommand(db, cfg, targets, key, saved, label) {
  const {binding,input,host,origin,command} = saved;
  const store = reply=>storeScheduleReply(db,cfg,key,binding,input,reply);
  if (binding !== deliveryBinding(db,cfg)) return "The paired iMessage account changed.";
  const target = targets.find(item=>item.host === host && item.origin === origin);
  if (!target) return store(scheduleUnconfirmed);
  try {
    const {job,runs} = await target.api("/api/schedules",command);
    if (job?.id !== command.id || command.op !== "status" &&
        (job.revision !== command.expected_revision+1 || job.active !== (command.op === "update"))) {
      return store(scheduleUnconfirmed);
    }
    const last = runs?.[0];
    const status = last ? "\nLatest run " + last.state.replaceAll("_"," ") +
      (job.delivery !== "chat" ? " · " + deliveryName[job.delivery] + " " + last.delivery_state.replaceAll("_"," ") : "") : "";
    const review = last?.email_review_id ? "\nReview this email in Kageha → Settings → Integrations → Gmail." : "";
    const video = {queued:"queued",rendering:"rendering",ready:"waiting for Gmail delivery",
      with_report:"included in the outgoing brief",dispatching:"sending",sent:"sent",
      failed:"did not complete",uncertain:"Gmail delivery unconfirmed"}[last?.media?.state];
    return store((command.op === "cancel" ? "Cancelled.\n" : "") + summary(job,label ? host : undefined) + status +
      (video ? "\nVideo " + video + "." : "") + review);
  } catch (error) {
    if (error.status === 409) return store(scheduleChanged);
    if ([400,401,403,404,422].includes(error.status)) return store(scheduleUnconfirmed);
    db.prepare("UPDATE personal_scheduled_commands SET retry=? WHERE id=?").run(Date.now()+15000,key);
    return checkingSchedule;
  }
}

async function scheduleInventory(targets) {
  return Promise.all(targets.map(async target=>{
    try {
      const {jobs} = await target.api("/api/schedules");
      if (!Array.isArray(jobs)) throw Error("Invalid schedule inventory");
      return {target,jobs};
    } catch { return {target,jobs:null}; }
  }));
}

export async function scheduledJobReply(db, cfg, api, input, alternatives = []) {
  const binding = deliveryBinding(db,cfg);
  if (input.channel !== "imessage" || !binding || input.quotedReceipt || input.document || input.documents?.length ||
      input.media || typeof input.id !== "string" || input.id.length > 200 || typeof input.text !== "string" ||
      input.text.length > 500) return null;
  const requested = commandFor(input.text);
  if (!requested) return null;
  const key = "schedule-" + createHash("sha256").update(input.id).digest("hex").slice(0,32);
  const reply = db.prepare(`SELECT i.text,i.reply,p.binding FROM inbox i
    LEFT JOIN personal_scheduled_outbox p ON p.id=? WHERE i.id=? AND i.channel='imessage'`).get(key,input.id);
  if (reply) return reply.binding === binding && reply.text === input.text ? reply.reply : "The schedule request no longer matches this message.";
  const targets = configuredScheduleTargets(cfg,api,alternatives);
  const unique = distinctScheduleTargets(targets);
  const showWorkspace = unique.length>1 || !!requested.host;
  const pending = db.prepare("SELECT args FROM personal_scheduled_commands WHERE id=?");
  const store = reply=>storeScheduleReply(db,cfg,key,binding,input,reply);
  const source = {id:input.id,text:input.text};
  const resume = row=>{
    let saved = JSON.parse(row.args);
    // Pre-existing commands only used the primary workspace. Pin them on retry.
    if (!saved.command) {
      if (saved.op !== requested.op || saved.client_request_id !== key || requested.host ||
          requested.op === "update" && saved.job?.timing?.time !== requested.time) return scheduleUnconfirmed;
      const legacy = saved;
      saved = {host:"personal",origin:targets[0].origin,binding,input:source,command:legacy};
      db.prepare("UPDATE personal_scheduled_commands SET args=? WHERE id=?").run(JSON.stringify(saved),key);
    }
    if (saved.binding !== binding || saved.input?.id !== input.id || saved.input.text !== input.text) return scheduleUnconfirmed;
    return applyScheduleCommand(db,cfg,targets,key,saved,showWorkspace);
  };
  const existing = pending.get(key);
  if (existing) return resume(existing);
  const selected = requested.host ? targets.filter(target=>target.host === requested.host) : unique;
  if (!selected.length) return store("That workspace isn’t connected to Kageha Personal.");
  const inventories = await scheduleInventory(selected);
  const admitted = pending.get(key);
  if (admitted) return resume(admitted);
  const unavailable = inventories.filter(item=>!item.jobs).map(({target})=>workspaceName[target.host]);
  const entries = inventories.flatMap(({target,jobs})=>(jobs || []).map(job=>({target,job})));
  const coverage = unavailable.length ? "I couldn’t check " + unavailable.join(", ") + "." : "";
  if (requested.op === "list") {
    const active = entries.filter(({job})=>job.active).sort((a,b)=>
      (Date.parse(a.job.next_run) || Infinity) - (Date.parse(b.job.next_run) || Infinity));
    const listed = active.slice(0,12).map(({job,target})=>summary(job,showWorkspace ? target.host : undefined));
    if (active.length>listed.length) listed.push(`Showing the next ${listed.length} of ${active.length} active schedules.`);
    if (!active.length && unavailable.length<inventories.length)
      listed.push(unavailable.length ? "There are no active schedules in the workspaces I could check." : "You have no active scheduled jobs.");
    if (coverage) listed.push(coverage);
    return store(listed.join("\n\n"));
  }
  if (coverage) return store(coverage + " To target one workspace, include its name after the schedule ID.");
  const byId = entries.filter(({job})=>job.id === requested.target);
  const matching = byId.length ? byId : entries.filter(({job})=>job.active && job.name.toLowerCase() === requested.target.toLowerCase());
  if (!matching.length) return store("I couldn’t find that scheduled job. Text “list scheduled jobs” for names and IDs.");
  if (matching.length>1) {
    return store("More than one schedule matches. Use the schedule ID followed by the workspace name, such as “in Email workspace”.\n\n" +
      matching.slice(0,12).map(({job,target})=>summary(job,target.host)).join("\n\n"));
  }
  const {target,job} = matching[0];
  const command = {op:requested.op,id:job.id,expected_revision:job.revision,client_request_id:key};
  if (requested.op === "update") command.job = {timing:{time:requested.time}};
  const intent = {host:target.host,origin:target.origin,binding,input:source,command};
  db.prepare("INSERT OR IGNORE INTO personal_scheduled_commands(id,args,retry) VALUES (?,?,?)")
    .run(key,JSON.stringify(intent),Date.now()+30000);
  return resume(pending.get(key));
}

export function scheduledCommandWorker(db, cfg, api, alternatives) {
  const targets = configuredScheduleTargets(cfg,api,alternatives);
  let active = false;
  return async () => {
    const binding = deliveryBinding(db,cfg);
    if (active || !binding) return;
    const next = db.prepare(`SELECT c.id,c.args FROM personal_scheduled_commands c WHERE c.retry<=?
      AND json_extract(c.args,'$.binding')=? AND NOT EXISTS(SELECT 1 FROM inbox i
        WHERE i.id=json_extract(c.args,'$.input.id') AND i.channel='imessage')
      ORDER BY c.retry,c.rowid LIMIT 1`).get(Date.now(),binding);
    if (!next) return;
    active = true;
    try {
      const saved = JSON.parse(next.args);
      await applyScheduleCommand(db,cfg,targets,next.id,saved,saved.host !== "personal" || distinctScheduleTargets(targets).length>1);
    } finally { active = false; }
  };
}

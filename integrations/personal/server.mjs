import { configureContinuity } from "./continuity.mjs";
import { instagramQuotedSlideMotion, instagramScreenshotMediaIntent, topicReceiver } from "./topic-routing.mjs";
import { reservationFollowup } from "./reservation-followup.mjs";
import { decodeFiles, mediaBodyLimit } from "./message-media.mjs";
import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
import twilio from "twilio";
import {
  active,
  atomic,
  flushDigest,
  journal,
  markOffered,
  notice,
  receive,
  watch,
} from "./assistant.mjs";
import { action, activeTaskForTurn, initActions } from "./actions.mjs";
import { taskHandoff } from "./task-handoff.mjs";
import { alternateScheduledWorkspaces, initScheduledJobs, scheduledCommandWorker, scheduledJob, scheduledJobReply } from "./scheduled-jobs.mjs";
import { canSendGmailWhatsApp, gmailDeliveryQueue } from "./gmail-delivery.mjs";
import { gmailInvitationWatch } from "./gmail-invitation-watch.mjs";
import { attachment, ownerFileId, pageServer, queueSavedDraftSlides } from "./results.mjs";
import { backend, restoreInstagramSourceCaption, worker } from "./runtime.mjs";
import { hostedDesk } from "./hosted.mjs";
import { carrier, same } from "./carrier.mjs";
import { harnessRepair } from "./harness-repair.mjs";
import { instagramCaptionEdit, instagramCaptionTarget, instagramScreenshotIntent, instagramSource, isInstagramCaptionImage } from "./instagram-assets.mjs";
import { historicalInstagramScreenshotSource, instagramDeliveredSlidesSighting, instagramLookupContinuation, instagramQuotedCaptionConfirmation, instagramScreenshotSighting, recentInstagramDraftReview } from "./instagram-screenshot.mjs";
import { instagramDesk } from "./instagram.mjs";
import { imageText } from "./image-text.mjs";
import { migrateMonitors, monitorWorker, retireMonitor, setMonitor } from "./monitors.mjs";

async function body(req, limit) {
  let size = 0;
  const parts = [];
  for await (const part of req) {
    size += part.length;
    if (size > limit)
      throw Object.assign(Error("Request too large"), { status: 413 });
    parts.push(part);
  }
  return Buffer.concat(parts).toString("utf8");
}

async function audio(url, cfg) {
  let u = new URL(url);
  if (
    u.origin !== "https://api.twilio.com" ||
    !u.pathname.startsWith("/2010-04-01/Accounts/" + cfg.sid + "/Messages/") ||
    !/\/Media\/ME[a-f0-9]{32}$/i.test(u.pathname)
  )
    throw Error("Unsupported audio media URL");
  let res = await fetch(u, {
    headers: {
      Authorization:
        "Basic " + Buffer.from(cfg.sid + ":" + cfg.auth).toString("base64"),
    },
    redirect: "manual",
    signal: AbortSignal.timeout(15000),
  });
  if ([301, 302, 303, 307, 308].includes(res.status)) {
    u = new URL(res.headers.get("location"), u);
    if (
      u.protocol !== "https:" ||
      u.username ||
      u.password ||
      !/(^|\.)(twiliocdn\.com|twilio\.com)$/.test(u.hostname)
    )
      throw Error("Unexpected media host");
    res = await fetch(u, {
      redirect: "error",
      signal: AbortSignal.timeout(15000),
    });
  }
  if (!res.ok) throw Error("Audio download failed");
  const mime = res.headers.get("content-type")?.split(";")[0] || "";
  if (!mime.startsWith("audio/")) throw Error("Expected an audio note");
  const data = [];
  let n = 0;
  for await (const part of res.body) {
    n += part.length;
    if (n > 8 * 1024 * 1024)
      throw Object.assign(Error("Voice note exceeds 8 MiB"), { status: 400 });
    data.push(part);
  }
  return new Blob(data, { type: mime });
}

export function createService(cfg, db, options = {}) {
  if (cfg.permissionProfile !== undefined && !["ask", "full"].includes(cfg.permissionProfile)) {
    throw Error("permissionProfile must be ask or full");
  }
  const validModel = id => typeof id === "string" && !!id.trim() && id === id.trim() &&
    Buffer.byteLength(id) <= 256 && !/[\x00-\x1f\x7f]/.test(id);
  for (const settings of [cfg,cfg.messagingWorkspace].filter(Boolean)) {
    if (settings.channelModels !== undefined && (!Array.isArray(settings.channelModels) ||
      settings.channelModels.length > 8 || !settings.channelModels.every(validModel))) {
      throw Error("channelModels must be an ordered array of up to eight model IDs");
    }
    if (settings.mediaModel !== undefined && !validModel(settings.mediaModel))
      throw Error("mediaModel must be a model ID");
  }
  configureContinuity(db,cfg.personalContinuity);
  initActions(db);
  initScheduledJobs(db, cfg);
  db.exec(`CREATE TABLE IF NOT EXISTS instagram_caption_targets(task INTEGER PRIMARY KEY, id TEXT NOT NULL,
    version TEXT NOT NULL, saved TEXT)`);
  const api = options.api || backend(cfg.backend, cfg.backendToken);
  const workspaceApi = cfg.messagingWorkspace && backend(
    cfg.messagingWorkspace.origin, fs.readFileSync(cfg.messagingWorkspace.tokenFile, "utf8").trim(),
  );
  const emailWorkspace = cfg.emailCommandWorkspace;
  const emailWorkspaceApi = cfg.hosted && emailWorkspace ? backend(
    emailWorkspace.origin, fs.readFileSync(emailWorkspace.tokenFile, "utf8").trim(),
  ) : undefined;
  const emailApi = emailWorkspaceApi || workspaceApi || api;
  const handoff = taskHandoff(db,cfg,workspaceApi || api);
  const sharedApi = cfg.agentBackend && backend(cfg.agentBackend,fs.readFileSync(cfg.agentTokenFile,"utf8").trim());
  const scheduleWorkspaces = alternateScheduledWorkspaces(cfg,sharedApi,workspaceApi,emailWorkspaceApi);
  const pollScheduleCommands = scheduledCommandWorker(db,cfg,api,scheduleWorkspaces);
  const gmailDelivery = gmailDeliveryQueue(db, cfg, emailApi);
  const instagram = cfg.hosted && options.instagramKey
    ? instagramDesk(db, cfg.hosted.origin, options.instagramKey, {suggested:cfg.instagramSetup,request:options.instagramRequest,
      notify:(id,channel,text,draft)=>atomic(db,()=>{
        if (db.prepare("SELECT 1 FROM outbox WHERE id=?").get(id)) return;
        db.prepare(`UPDATE tasks SET progress=?,state=? WHERE id IN (SELECT task FROM instagram_requests WHERE source=?)
          AND channel=? AND state IN ('unverified','success','failed')`)
          .run(text,draft.permalink ? "success" : draft.state === "uncertain" ? "unverified" : "failed",draft.source,channel);
        notice(db,id,channel,text);
      })})
    : null;
  const receiveTopic = topicReceiver(db,cfg,api,receive);
  const recognizeText = options.imageText || imageText;
  const arrive = db.prepare("SELECT reply FROM inbox WHERE id=?");
  const screenshotReads = new Map();
  async function receivePhone(input) {
    const scheduled = await scheduledJobReply(db,cfg,api,input,scheduleWorkspaces);
    if (scheduled != null) return scheduled;
    const {id,channel,text,quotedReceipt,documents,messageTime} = input;
    let instagramScreenshot = null;
    let instagramHistoricalScreenshot = null;
    const draftContext = instagram && channel === "imessage" && id.startsWith("linq:") &&
      [true,"imessage"].includes(cfg.personalContinuity) && !input.standaloneMemory && !input.media;
    const withoutAttachment = !documents?.length && !input.document;
    const lookupContinuation = draftContext && withoutAttachment && instagramLookupContinuation(text);
    const scope = {id,channel,quotedReceipt,messageTime,lookupContinuation};
    const mediaIntent = draftContext && instagramScreenshotMediaIntent(text);
    const quotedConfirmation = draftContext && withoutAttachment && instagramQuotedCaptionConfirmation(db,{...scope,text});
    const screenshotIntent = draftContext && (mediaIntent ||
      (lookupContinuation ? "lookup" : quotedConfirmation ? "reference" : instagramScreenshotIntent(text)));
    const individual = !!quotedReceipt && instagramQuotedSlideMotion(text);
    const delivered = draftContext && withoutAttachment && (mediaIntent || individual || screenshotIntent === "lookup") &&
      instagramDeliveredSlidesSighting(db,scope,{individual,carousel:mediaIntent === "slides" || screenshotIntent === "lookup",motion:mediaIntent === "motion"});
    const boundDelivery = delivered?.ambiguous ? null : delivered;
    const savedSighting = screenshotIntent && withoutAttachment && !boundDelivery && instagramScreenshotSighting(db,scope);
    const stagedReview = screenshotIntent === "edit" && withoutAttachment && !quotedReceipt && recentInstagramDraftReview(db,scope);
    const historical = screenshotIntent && withoutAttachment && !boundDelivery && !savedSighting && !stagedReview &&
      historicalInstagramScreenshotSource(db,scope,{withBytes:true});
    const image = screenshotIntent && documents && isInstagramCaptionImage(documents) && documents[0];
    if (image || historical) {
      const saved = arrive.get(id);
      if (saved) return saved.reply;
      const readKey = historical ? "history:"+historical.id : id;
      let result = screenshotReads.get(readKey);
      if (!result) {
        result = Promise.resolve().then(()=>recognizeText((historical || image).bytes))
          .then(lines=>instagram.identifyScreenshot(lines)).catch(()=>null);
        screenshotReads.set(readKey,result);
      }
      try {
        const found = await result;
        if (historical && found) instagramHistoricalScreenshot = {source:historical.id,draft:found};
        else instagramScreenshot = found;
      } finally { if (screenshotReads.get(readKey) === result) screenshotReads.delete(readKey); }
    }
    const routed = {...input,instagramEnabled:!!instagram,instagramLookup:instagram?.lookup,
      instagramMotionLookup:instagram?.motionLookup,instagramMotionSource:instagram?.motionSource,instagramScreenshot,instagramHistoricalScreenshot,
      instagramDeliverSlides:instagram && ((source,channel,request)=>queueSavedDraftSlides(db,source,channel,request,cfg,notice)),
      instagramCaptionPin:pinCaptionTarget,connectionOrigin:cfg.hosted?.origin};
    if (delivered || savedSighting || stagedReview || instagramHistoricalScreenshot) return receive(db,routed);
    return receiveTopic(routed);
  }
  const hosted = cfg.hosted ? hostedDesk(db,cfg,api,instagram,receivePhone,emailApi,handoff) : null;
  const reservations = (options.createReservations || reservationFollowup)(db,cfg,api,hosted?.desk);
  migrateMonitors(db);
  const pollMonitors = monitorWorker(db, api);
  const pollInvitation = gmailInvitationWatch(db, cfg, api);
  const transport = carrier(
    db,
    cfg,
    options.client ||
      (cfg.sid && cfg.auth
        ? twilio(cfg.sid, cfg.auth, { timeout: 9000, autoRetry: false })
        : null),
    receivePhone,
  );
  const repair = cfg.harnessRepair && harnessRepair(db,cfg.harnessRepair,options.repairApi ||
    (() => {
      const endpoint = new URL(cfg.harnessRepair.origin);
      if (!["127.0.0.1","[::1]","localhost"].includes(endpoint.hostname) ||
          [cfg.backend,cfg.agentBackend,cfg.messagingWorkspace?.origin].filter(Boolean)
            .some(active => new URL(active).origin === endpoint.origin))
        throw Error("Harness repairs require a separate loopback maintenance profile");
      return backend(endpoint.href,fs.readFileSync(cfg.harnessRepair.tokenFile,"utf8").trim());
    })());
  const verifyInstagram = instagram && (query => instagram({op:"instagram_verify",...query}));
  const stageInstagram = instagram && (args => instagram({op:"instagram_stage",...args},undefined,{internal:true}));
  const sourceRoute = db.prepare(`SELECT r.host FROM task_routes r JOIN tasks t ON t.id=r.task
    WHERE t.id=? OR t.session=(SELECT session FROM tasks WHERE id=?) ORDER BY (t.id=?) DESC,t.id DESC LIMIT 1`);
  const restoreInstagramCaption = source => {
    const sourceApis = {personal:api,workspace:workspaceApi,shared:sharedApi};
    const host = sourceRoute.get(source,source,source)?.host ?? "personal";
    return restoreInstagramSourceCaption(db,sourceApis[host],source);
  };
  const captionTargetRow = db.prepare("SELECT id,version,saved FROM instagram_caption_targets WHERE task=?");
  function pinCaptionTarget(task, draft) {
    if (!draft || !instagramCaptionEdit(task.text)) return null;
    db.prepare("INSERT OR IGNORE INTO instagram_caption_targets(task,id,version) VALUES(?,?,?)")
      .run(task.id,draft.id,draft.version);
    const pinned = captionTargetRow.get(task.id);
    return pinned.id === draft.id && pinned.version === draft.version ? draft : null;
  }
  function currentCaptionTarget(task, evidence) {
    if (!instagram || !instagramCaptionEdit(task.text)) return null;
    const existing = captionTargetRow.get(task.id);
    const exact = existing && instagram.lookup({id:existing.id}).drafts[0];
    if (existing) {
      if (exact?.version !== existing.version || evidence?.requireExactEvidence &&
          instagramCaptionTarget(db,instagram.lookup,task,cfg.hosted.origin,evidence)?.id !== existing.id) return null;
      return exact;
    }
    return pinCaptionTarget(task,instagramCaptionTarget(db,instagram.lookup,task,cfg.hosted.origin,evidence));
  }
  const taskConfig = {...cfg, stageInstagram, verifyInstagram, ...(instagram && {
    restoreInstagramCaption,
    instagramCaptionTarget:currentCaptionTarget,
    instagramCaptionReceipt:task => JSON.parse(captionTargetRow.get(task)?.saved ?? "null"),
  }), reportHarnessDefect:repair?.report,
    reservationFollowup:reservations.handle,
    ...(hosted && {
      hostedCompletion:hosted.completion,
      hostedAllowNarrative:hosted.allowNarrative,
      hostedAvailabilityStep:hosted.availabilityStep,
      hostedUsage:hosted.usage,
      hostedBrowserSubmission:hosted.browserSubmission,
      hostedCheckoutResult:hosted.checkoutResult,
      hostedCheckoutCancellationStatus:hosted.checkoutCancellationStatus,
      hostedStopCheckoutBeforeRelease:hosted.stopCheckoutBeforeRelease,
      hostedAppointmentPreparation:hosted.prepareInboxAppointment,
      hostedRefreshAppointmentTime:hosted.refreshAppointmentTime,
      hostedAppointmentPreparationSource:hosted.appointmentPreparationSource,
      hostedReferenceHold:hosted.referenceHold,
      hostedReconciliationMarker:hosted.reconciliationMarker,
      hostedValidateReconciliation:hosted.validateReconciliation,
    }),
  };
  const tick = worker(db, api, async (media, session, selected = api) => {
    const blob = await audio(media, cfg);
    const form = new FormData();
    form.set(
      "file",
      blob,
      "voice." +
        ({
          "audio/ogg": "ogg",
          "audio/mpeg": "mp3",
          "audio/mp4": "m4a",
          "audio/wav": "wav",
        }[blob.type] || "webm"),
    );
    const result = await selected("/api/sessions/" + session + "/stt", form);
    if (!result.text?.trim())
      throw Object.assign(Error("No speech was recognized"), { status: 400 });
    return result.text;
  }, taskConfig, sharedApi, workspaceApi, emailWorkspaceApi);
  const configuredWatches = [...(cfg.watches || [])];
  if (cfg.monitorInboxAndCalendar)
    configuredWatches.push({
      id: "inbox-calendar",
      monitor: "inbox_calendar",
      minutes: 30,
      channel: cfg.defaultChannel || "local",
      instruction: "Check connected mail and calendar",
    });
  for (const w of configuredWatches) {
    // Only create configured watches once, including after a one-shot fires.
    atomic(db, () => {
      if (
        db
          .prepare("INSERT OR IGNORE INTO meta VALUES(?,?)")
          .run("configured-watch:" + w.id, "1").changes
      ) {
        watch(
          db,
          "config:" + w.id,
          w.instruction,
          Date.now() + 60000,
          w.minutes * 60000,
          w.channel,
        );
        if (w.minutes) {
          const id = "config:" + w.id;
          const stopAt = w.id === "inbox-calendar" ? null : Date.parse(w.stop_at);
          if (w.monitor === "inbox_calendar" && (stopAt === null || stopAt > Date.now() + 60000))
            setMonitor(db, id, w.monitor, stopAt);
          else retireMonitor(db, id, "needs_deadline");
        }
      }
    });
  }
  let sending = false;
  async function dispatch() {
    if (hosted?.suspended() || sending || !cfg.sid || !cfg.auth) return;
    sending = true;
    try {
      const rows = db
        .prepare(
          "SELECT * FROM outbox WHERE (channel='sms' OR (channel='whatsapp' AND ?=0)) AND state='pending' AND retry<=? ORDER BY rowid LIMIT 32",
        )
        .all(cfg.whatsappSelfChat ? 1 : 0, Date.now());
      for (const row of rows) await transport.deliver(row);
      for (const row of db
        .prepare(
          "SELECT * FROM calls WHERE status='authorized' ORDER BY rowid LIMIT 4",
        )
        .all())
        await transport.dial(row);
    } finally {
      sending = false;
    }
  }
  let notificationsDue = 0;
  let checkingNotifications = false;
  function refreshNotifications() {
    if (!hosted || checkingNotifications || Date.now() < notificationsDue) return;
    checkingNotifications = true;
    void hosted.notifyChanges().catch(() => console.error("Desk notifications unavailable")).finally(() => {
      notificationsDue = Date.now() + 4000;
      checkingNotifications = false;
    });
  }
  const server = http.createServer(async (req, res) => {
    const u = new URL(req.url, "http://localhost"),
      route = u.pathname;
    try {
      if (req.method !== "POST")
        throw Object.assign(Error("POST required"), { status: 405 });
      const auth = req.headers.authorization;
      let out,
        type = "application/json";
      if (route.startsWith("/carrier/")) {
        if(hosted?.suspended())throw Object.assign(Error("Instance suspended"),{status:403});
        if (
          !cfg.sid ||
          !cfg.auth ||
          !req.headers["content-type"]?.startsWith(
            "application/x-www-form-urlencoded",
          )
        )
          throw Object.assign(Error("Carrier disabled or invalid body"), {
            status: 403,
          });
        const form = new URLSearchParams(await body(req, 65536));
        const params = Object.fromEntries(form);
        if (
          Object.keys(params).length !== [...form].length ||
          !twilio.validateRequest(
            cfg.auth,
            String(req.headers["x-twilio-signature"] || ""),
            cfg.publicUrl + req.url,
            params,
          )
        )
          throw Object.assign(Error("Invalid carrier signature"), {
            status: 403,
          });
        out = await transport.incoming(route, u, params);
        type = "text/xml";
      } else if (route.startsWith("/hosted/")) {
        if (!hosted || req.headers["x-personal-owner"]!==cfg.ownerPhone || !same(auth, "Bearer " + cfg.hosted.token)) throw Object.assign(Error("Unauthorized"), {status:403});
        const limit = route === "/hosted/inbox" ? 23*1024*1024 : route === "/hosted/reference-upload" ? mediaBodyLimit : 65536;
        const data = JSON.parse(await body(req,limit));
        if(hosted.suspended() && !["/hosted/suspend","/hosted/metrics"].includes(route)) throw Object.assign(Error("Instance suspended"),{status:403});
        switch(route) {
          case "/hosted/metrics": out=await hosted.metrics(); break;
          case "/hosted/suspend": out=await hosted.suspend(); break;
          case "/hosted/inbox": out=await hosted.inbox(data); break;
          case "/hosted/desk": out=await hosted.owner(data,{slot:req.headers["x-personal-slot"]}); break;
          case "/hosted/reference-upload": out=await hosted.uploadReference(data); break;
          case "/hosted/instagram-preview":
          case "/hosted/instagram-media": {
            const jpeg = instagram?.file(data,route === "/hosted/instagram-media");
            if (!jpeg) throw Object.assign(Error("Image unavailable"),{status:404});
            res.writeHead(200,{"content-type":"image/jpeg","content-length":jpeg.length});
            res.end(jpeg);
            return;
          }
          case "/hosted/allow-delivery": out=hosted.allowDelivery(data.id); break;
          case "/hosted/outbox":
            refreshNotifications();
            out=hosted.outbox(data.acknowledgements,data.tapbacks);
            break;
          case "/hosted/receipt": out=hosted.messageReceipt(data); break;
          case "/hosted/tapback": out=hosted.tapback(data); break;
          case "/hosted/delivery-video": {
            const file = typeof data.id === "string" && db.prepare(`
              SELECT f.mime,b.bytes FROM outbox o JOIN result_delivery d ON d.id=o.id
              JOIN result_files f ON f.id=d.file JOIN result_bytes b ON b.hash=f.hash
              WHERE o.id=? AND o.channel='imessage' AND o.state='pending'
              AND (f.mime IN ('video/mp4','video/quicktime','video/x-m4v')
                OR (f.mime='image/jpeg' AND f.name='scheduled-screenshot.jpg' AND length(b.bytes)<=3145728
                  AND EXISTS(SELECT 1 FROM personal_scheduled_jobs j WHERE j.task=f.task)))
              AND length(b.bytes) BETWEEN 1 AND ?
            `).get(data.id, 16 * 1024 * 1024);
            if (!file) throw Object.assign(Error("Video unavailable"), {status:404});
            res.writeHead(200, {"content-type":file.mime, "content-length":file.bytes.length});
            res.end(file.bytes);
            return;
          }
          case "/hosted/file": {
            const file=db.prepare("SELECT mime,bytes FROM result_files JOIN result_bytes USING(hash) WHERE id=?").get(ownerFileId(data.id,cfg.hosted.token));
            if(!file) throw Object.assign(Error("File unavailable"),{status:404});
            res.writeHead(200,{"content-type":file.mime});
            res.end(file.bytes);
            return;
          }
          default: throw Object.assign(Error("Unknown route"),{status:404});
        }
      } else if (route.startsWith("/bridge/")) {
        if (hosted) throw Object.assign(Error("Managed iMessage is enabled"), {status:403});
        if (!cfg.bridgeToken || !same(auth, "Bearer " + cfg.bridgeToken))
          throw Object.assign(Error("Unknown bridge"), { status: 403 });
        const data = JSON.parse((await body(req, route === "/bridge/receive" ? mediaBodyLimit : 65536)) || "{}");
        if (route === "/bridge/attachment") {
          const owned = db
            .prepare(
              "SELECT 1 FROM outbox WHERE id=? AND channel='imessage' AND state='pending'",
            )
            .get(data.id);
          const file = owned && attachment(db, data.id);
          if (!file)
            throw Object.assign(Error("File unavailable"), { status: 404 });
          res.writeHead(200, {
            "Content-Type": file.mime,
            "Content-Length": file.bytes.length,
          });
          res.end(file.bytes);
          return;
        } else if (route === "/bridge/receive") {
          if (typeof data.id !== "string" || !data.id.trim())
            throw Error("Missing message ID");
          if (!cfg.macOwner || data.sender !== cfg.macOwner)
            throw Object.assign(Error("Unknown owner"), { status: 403 });
          const files = decodeFiles(data.files);
          out = {
            reply: await receivePhone({
              id: "imsg:" + data.id,
              channel: "imessage",
              text: data.text,
              documents: files,
              document: files[0],
            }),
          };
        } else if (route === "/bridge/poll") {
          db.prepare("INSERT OR REPLACE INTO meta VALUES('mac-seen',?)").run(
            String(Date.now()),
          );
          const messages = db
            .prepare(
              "SELECT o.id,o.text,f.name AS attachment FROM outbox o LEFT JOIN result_delivery d ON d.id=o.id LEFT JOIN result_files f ON f.id=d.file WHERE channel='imessage' AND state='pending' ORDER BY o.rowid LIMIT 10",
            )
            .all();
          for (const item of messages) markOffered(db, item.id);
          const files = db
            .prepare(
              "SELECT id,path FROM reveals WHERE status='authorized' ORDER BY rowid LIMIT 4",
            )
            .all();
          out = { messages, files };
        } else if (route === "/bridge/receipt") {
          if (!["sent", "uncertain", "failed"].includes(data.state))
            throw Error("Invalid receipt");
          atomic(db, () => {
            if (data.kind === "message")
              db.prepare(
                "UPDATE outbox SET state=? WHERE channel='imessage' AND id=? AND state='pending'",
              ).run(data.state, data.id);
            else if (data.kind === "file") {
              const r = db
                .prepare(
                  "SELECT task,channel FROM reveals WHERE id=? AND status='authorized'",
                )
                .get(data.id);
              if (r) {
                db.prepare("UPDATE reveals SET status=? WHERE id=?").run(
                  data.state,
                  data.id,
                );
                notice(
                  db,
                  "mac-result:" + data.id,
                  r.channel,
                  "#" +
                    r.task +
                    " Finder reveal " +
                    (data.state === "sent" ? "dispatched" : data.state) +
                    ".",
                );
              }
            } else throw Error("Invalid receipt kind");
          });
          out = { ok: true };
        } else throw Object.assign(Error("Unknown route"), { status: 404 });
      } else if (route.startsWith("/owner/")) {
        if (!same(auth, "Bearer " + cfg.backendToken))
          throw Object.assign(Error("Unauthorized"), { status: 403 });
        const data = JSON.parse((await body(req, 64000)) || "{}");
        if (route === "/owner/message") {
          if (typeof data.id !== "string" || !data.id.trim())
            throw Error("Missing message ID");
          out = {
            reply: receive(db, {
              id: "local:" + data.id,
              channel: "local",
              text: data.text,
            }),
          };
        } else if (route === "/owner/tasks")
          out = {
            tasks: db
              .prepare(
                "SELECT id,text,state,progress,session FROM tasks ORDER BY id DESC LIMIT 30",
              )
              .all(),
          };
        else if (route === "/owner/delivery")
          out = {
            messages: db
              .prepare(
                "SELECT rowid AS cursor,text FROM outbox WHERE channel='local' AND rowid>? ORDER BY rowid LIMIT 100",
              )
              .all(Number(data.after) || 0),
          };
        else throw Object.assign(Error("Unknown route"), { status: 404 });
      } else if (route.startsWith("/internal/")) {
        if (!cfg.toolToken || !same(auth, "Bearer " + cfg.toolToken))
          throw Object.assign(Error("Unauthorized"), { status: 403 });
        const data = JSON.parse((await body(req, 65536)) || "{}");
        if (route === "/internal/task-handoff") {
          if (hosted?.suspended()) throw Object.assign(Error("Instance suspended"), {status: 403});
          out = handoff.track(data);
        } else if (route === "/internal/scheduled-job") {
          if (hosted?.suspended()) throw Object.assign(Error("Instance suspended"), {status: 403});
          out = scheduledJob(db, cfg, data);
        } else if (route === "/internal/gmail-delivery") {
          if (hosted?.suspended()) throw Object.assign(Error("Instance suspended"), {status: 403});
          out = gmailDelivery.track(data);
        } else if (route === "/internal/action") {
          if(hosted?.suspended()) throw Object.assign(Error("Instance suspended"),{status:403});
          // A task started in the private WebUI can use the same personal tools.
          if (
            !db
              .prepare(
                "SELECT 1 FROM tasks WHERE session=? AND state IN ('queued','working','waiting')",
              )
              .get(data.session || "")
          ) {
            if (
              !/^[a-z0-9-]{1,80}$/i.test(data.session) ||
              !/^[0-9a-f]{32}$/.test(data.turn)
            )
              throw Error("Unknown task");
            const r = await api(
              "/api/sessions/" +
                data.session +
                "/events?turn_id=" +
                data.turn +
                "&include_live=0&limit=1",
            );
            if (!r.turn?.running || r.turn.turn_id !== data.turn)
              throw Error("Unknown active task");
            db.prepare(
              "INSERT OR IGNORE INTO tasks(request,text,channel,session,turn,state) VALUES(?,?,?,?,?,'working')",
            ).run(
              r.turn.request_id,
              "Task from the Kageha web UI",
              cfg.defaultChannel || "local",
              data.session,
              data.turn,
            );
          }
          if (data.action === "personal_instagram") {
            const task = activeTaskForTurn(db, data.session, data.turn);
            if (!instagram || !task)
              throw Object.assign(Error("Instagram is unavailable in this turn."), {status:403});
            const args = data.arguments || {};
            if (args.op === "profile") {
              const result = await instagram({op:"instagram_profile"});
              out = {username:result.username,mediaCount:result.mediaCount,canPublish:result.canPublish};
            } else if (args.op === "find") {
              const pinned = currentCaptionTarget(task);
              out = pinned ? {total:1,drafts:[pinned]} : instagram.lookup({id:args.id,query:args.query,
                work:db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(task.id)?.work});
              if (!pinned && out.total === 1 && (args.id || args.query?.trim().length >= 16))
                pinCaptionTarget(task,out.drafts[0]);
            } else if (args.op === "edit_caption") {
              const pinned = captionTargetRow.get(task.id);
              if (!instagramCaptionEdit(task.text) || !pinned || pinned.id !== args.id || pinned.version !== args.version)
                throw Object.assign(Error("Use find to identify one exact saved draft from the owner's caption request."),{status:409});
              const saved = JSON.parse(pinned.saved ?? "null");
              if (saved) {
                if (saved.caption !== args.caption)
                  throw Object.assign(Error("A caption has already been saved for this request."),{status:409});
                out = saved;
              } else {
                out = await instagram({op:"instagram_edit",id:pinned.id,version:pinned.version,caption:args.caption},undefined,{internal:true});
                db.prepare("UPDATE instagram_caption_targets SET saved=? WHERE task=? AND id=? AND version=?")
                  .run(JSON.stringify(out),task.id,pinned.id,pinned.version);
              }
            } else if (args.op === "stage") {
              if (instagramCaptionEdit(task.text))
                throw Object.assign(Error("A caption revision must edit the existing draft. Use find and edit_caption."),{status:409});
              const {source,choices} = instagramSource(db,task.channel,{
                work:db.prepare("SELECT work FROM personal_work_runs WHERE task=?").get(task.id)?.work,
              });
              if (!source) out = {state:"missing_assets",choices:choices.map(item=>item.label)};
              else {
                await restoreInstagramCaption(source.id);
                if (activeTaskForTurn(db,data.session,data.turn)?.id !== task.id)
                  throw Object.assign(Error("This Instagram draft request is no longer active."),{status:409});
                out = await stageInstagram({source:source.id,channel:task.channel,caption:args.caption});
              }
            } else if (args.op === "draft" && typeof data.id === "string" && data.id.length <= 200) {
              if (instagramCaptionEdit(task.text))
                throw Object.assign(Error("A caption revision must edit the existing draft. Use find and edit_caption."),{status:409});
              const result = await instagram({op:"instagram_draft",caption:args.caption,photos:args.photos},
                data.turn + ":" + data.id,{internal:true,task:task.id});
              out = {state:"draft",...result};
            } else throw Object.assign(Error("Use Instagram to find, edit or save a private draft, or read the connected profile."), {status:400});
          } else if (data.action === "personal_errand") {
            if (!hosted) throw Error("The personal errands desk is disabled");
            out = await hosted.agent(data);
          } else if(hosted && data.action==="personal_call")out=await hosted.vendorCall(data);
          else out = action(db, cfg, data);
        } else if (route === "/internal/health")
          out = {
            tasks: active(db).length,
            macLastSeen: Number(
              db.prepare("SELECT value FROM meta WHERE id='mac-seen'").get()
                ?.value || 0,
            ),
            delivery: db
              .prepare(
                "SELECT state,count(*) AS count FROM outbox GROUP BY state",
              )
              .all(),
          };
        else throw Object.assign(Error("Unknown route"), { status: 404 });
      } else throw Object.assign(Error("Unknown route"), { status: 404 });
      if (["/hosted/inbox", "/hosted/reference-upload", "/bridge/receive", "/carrier/message", "/owner/message"].includes(route) && !hosted?.suspended()) tick();
      res.writeHead(200, { "Content-Type": type });
      res.end(type === "text/xml" ? out : JSON.stringify(out));
    } catch (e) {
      res.writeHead(e.status || 400, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: e.message }));
    }
  });
  server.on("phone-inbound", () => { if (!hosted?.suspended()) tick(); });
  const zone = cfg.timezone || "UTC";
  new Intl.DateTimeFormat("en", { timeZone: zone });
  const timer = setInterval(() => {
    if(hosted?.suspended())return;
    void pollScheduleCommands().catch(() => console.error("Scheduled command queue unavailable"));
    void gmailDelivery.tick().catch(() => console.error("Gmail delivery queue unavailable"));
    pollMonitors();
    void repair?.tick().catch(() => console.error("Harness repair queue unavailable"));
    void instagram?.tick().catch(() => console.error("Instagram publication worker unavailable"));
    void reservations.poll();
    void pollInvitation();
    void hosted?.pollEvents();
    void handoff.flush(hosted?.suspended()).catch(() => console.error("Task handoff reply queue unavailable"));
    refreshNotifications();
    tick();
    if (!hosted || !hosted.digestMuted()) flushDigest(db, zone, cfg.digestHour ?? 18);
    void dispatch().catch(() => console.error("Carrier dispatch unavailable"));
  }, 400);
  server.once("close", () => {
    clearInterval(timer);
    pollMonitors.close();
  });
  server.canSendWhatsAppHandoff = (id,owner) => !hosted?.suspended() && handoff.canDispatch(id,"whatsapp",owner);
  server.receiveLinkedWhatsApp = async input => {
    const handled = await handoff.reply(input,hosted?.suspended()) ?? await hosted?.whatsappInbox(input);
    const reply = handled || await receivePhone(input);
    server.emit("phone-inbound");
    return reply;
  };
  return server;
}

if (
  process.argv[1] &&
  pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url
) {
  process.umask(0o077);
  const cfg = JSON.parse(
    fs.readFileSync(process.argv[2] || "personal.json", "utf8"),
  );
  if (
    !cfg.backendToken ||
    !cfg.toolToken ||
    cfg.toolToken.length < 32 ||
    !cfg.bridgeToken ||
    cfg.bridgeToken.length < 32 ||
    cfg.toolToken === cfg.bridgeToken ||
    ((cfg.publicUrl || cfg.sid) && !/^https:\/\/[^/?#]+$/.test(cfg.publicUrl))
  )
    throw Error("Invalid personal setup; see README");
  if (
    cfg.sid &&
    (!/^AC[0-9a-f]{32}$/i.test(cfg.sid) ||
      !cfg.auth ||
      !/^\+[1-9]\d{6,14}$/.test(cfg.number) ||
      !/^\+[1-9]\d{6,14}$/.test(cfg.ownerPhone) ||
      !/^\d{6,12}$/.test(cfg.voicePin))
  )
    throw Error("Incomplete carrier setup");
  const db=journal(cfg.database);
  const keyFile = path.join(path.dirname(process.argv[2] || "personal.json"), "vault.key");
  const instagramKey = cfg.hosted && fs.existsSync(keyFile) ? fs.readFileSync(keyFile) : null;
  const server = createService(cfg, db, {instagramKey});
  if (cfg.sharePort) {
    if (cfg.shareOrigin && new URL(cfg.shareOrigin).origin !== cfg.shareOrigin)
      throw Error("Use an HTTPS share origin");
    if (cfg.shareOrigin && !cfg.shareOrigin.startsWith("https://"))
      throw Error("Use an HTTPS share origin");
    const pages = pageServer(db);
    pages.listen(cfg.sharePort, "127.0.0.1");
    server.once("close", () => pages.close());
  }
  if(cfg.whatsappSelfChat){
    const {linkedWhatsApp}=await import('../whatsapp-qr/personal.mjs');
    server.once("close", linkedWhatsApp(db, path.join(path.dirname(cfg.database), "whatsapp-device"),
      (_store, input) => server.receiveLinkedWhatsApp(input), undefined,
      (id, owner) => canSendGmailWhatsApp(db, cfg, id, owner), server.canSendWhatsAppHandoff));
  }
  server.listen(cfg.port || 8791, "127.0.0.1", () =>
    console.log("Kageha Personal listening on loopback."),
  );
}

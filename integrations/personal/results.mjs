// Delivery consumes the Rust harness's turn-scoped artifact list. Bytes are frozen
// before advancing the event cursor so retries never send a later revision.
import path from "node:path";
import { createHash, randomBytes, createHmac, timingSafeEqual } from "node:crypto";
import http from "node:http";
import mime from "mime-types";
import { inlineVideoLimit, inlineVideoMime } from "./imessage-video.mjs";

export function initResults(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS result_bytes(hash TEXT PRIMARY KEY, bytes BLOB NOT NULL);
    CREATE TABLE IF NOT EXISTS result_files(id TEXT PRIMARY KEY, task INTEGER, name TEXT, mime TEXT, hash TEXT, token TEXT UNIQUE);
    CREATE TABLE IF NOT EXISTS result_delivery(id TEXT PRIMARY KEY, file TEXT);
    CREATE TABLE IF NOT EXISTS result_video_link_only(hash TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS result_scene_motion(task INTEGER, ref TEXT, output_hash TEXT NOT NULL,
      action_hash TEXT NOT NULL, reviewed_hash TEXT NOT NULL, PRIMARY KEY(task,ref));
    CREATE TABLE IF NOT EXISTS task_routes(task INTEGER PRIMARY KEY,host TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS result_requests(id TEXT PRIMARY KEY, task INTEGER, channel TEXT, state TEXT DEFAULT 'pending');
    CREATE TABLE IF NOT EXISTS result_request_scopes(request TEXT PRIMARY KEY, kind TEXT NOT NULL, file TEXT);
    CREATE TABLE IF NOT EXISTS instagram_slide_deliveries(outbox TEXT PRIMARY KEY, request TEXT NOT NULL,
      draft TEXT NOT NULL, version TEXT NOT NULL, position INTEGER);
    CREATE INDEX IF NOT EXISTS instagram_slide_deliveries_request ON instagram_slide_deliveries(request);`);
}

export async function collectResults(api, session, event, request = "") {
  const files = [];
  for (const ref of new Set(event.turn_artifacts ?? event.artifacts ?? [])) {
    if (
      typeof ref !== "string" ||
      !/^(workspace\/outputs|artifacts)\//.test(ref) ||
      ref.split("/").some((s) => !s || s.startsWith(".")) ||
      /[\\\x00-\x1f]/.test(ref)
    )
      continue;
    const name = path.posix.basename(ref);
    try {
      const route =
        "/api/sessions/" +
        encodeURIComponent(session) +
        "/files/" +
        ref.split("/").map(encodeURIComponent).join("/");
      const bytes = await api.file(route);
      const hash = createHash("sha256").update(bytes).digest("hex");
      const expected = event.turn_artifact_hashes?.[ref];
      if (expected && hash !== expected) {
        files.push({ ref, name, error: "no longer matches the saved version" });
        continue;
      }
      files.push({
        ref,
        name,
        mime: mime.lookup(name) || "application/octet-stream",
        bytes,
        hash,
      });
    } catch (err) {
      // Transient transport failures retry the same cursor. A removed or oversized
      // file must not prevent delivery of the rest of a successful turn.
      if (![400, 403, 404, 413].includes(err.status)) throw err;
      files.push({
        ref,
        name,
        missing: err.status === 404,
        error:
          err.status === 413
            ? "exceeds the 64 MiB delivery limit"
            : "is no longer available",
      });
    }
  }
  if (!files.some(file => !file.error)) return files;
  // The turn journal also records temporary outputs that were deleted before completion.
  const mentioned = (request + "\n" + (event.message || "")).toLowerCase();
  return files.filter(file => !file.missing || mentioned.includes(file.name.toLowerCase()));
}

const inlineImages = new Set(["image/png","image/jpeg","image/webp","image/gif","image/heic","image/heif"]);

export function inlinePicture(file) {
  return !file.error && inlineImages.has(file.mime) && file.bytes?.length > 0 && file.bytes.length <= 16 * 1024 * 1024;
}

export function queueResults(db, task, channel, files, key, cfg, notice) {
  for (const file of files) {
    const id = task + ":" + file.ref;
    const out = key + ":" + file.ref;
    if (file.error) {
      notice(db, out, channel, file.name + " " + file.error + ".");
      continue;
    }
    db.prepare("INSERT OR IGNORE INTO result_bytes VALUES(?,?)").run(
      file.hash,
      file.bytes,
    );
    db.prepare("INSERT OR IGNORE INTO result_files VALUES(?,?,?,?,?,NULL)").run(
      id,
      task,
      file.name,
      file.mime,
      file.hash,
    );
    if (cfg.hosted && channel === "imessage") {
      const link=cfg.hosted.origin+"/api/personal/files/"+ownerFileLink(id,cfg.hosted.token);
      db.prepare("INSERT OR IGNORE INTO outbox(id,channel,text,created) VALUES(?,?,?,?)").run(out,channel,file.name+"\n"+link,Date.now());
      if (file.deliveryLinkOnly) db.prepare("INSERT OR IGNORE INTO result_video_link_only VALUES(?)").run(file.hash);
      const video = inlineVideoMime(file.mime) && !db.prepare("SELECT 1 FROM result_video_link_only WHERE hash=?").get(file.hash);
      const audio = ["audio/mp4","audio/mpeg","audio/aac","audio/wav","audio/wave","audio/x-wav",
        "audio/aiff","audio/x-aiff","audio/x-caf","audio/amr"].includes(file.mime);
      if(inlinePicture(file) || (file.bytes.length <= inlineVideoLimit && (video || audio)))
        db.prepare("INSERT OR IGNORE INTO result_delivery VALUES(?,?)").run(out,id);
      continue;
    }
    const native =
      channel === "imessage" ||
      (channel === "whatsapp" && cfg.whatsappSelfChat);
    if (channel === "local") {
      const record = db
        .prepare(
          "SELECT t.session,r.host FROM tasks t LEFT JOIN task_routes r ON r.task=t.id WHERE t.id=?",
        )
        .get(task);
      const backend =
        record?.host === "shared" ? cfg.agentBackend : cfg.backend;
      if (backend && record?.session) {
        notice(
          db,
          out,
          channel,
          new URL(
            "/api/sessions/" +
              encodeURIComponent(record.session) +
              "/files/" +
              file.ref.split("/").map(encodeURIComponent).join("/"),
            backend,
          ).href,
        );
      }
      continue;
    }
    const page = file.mime === "text/html";
    const origin =
      cfg.shareOrigin ||
      db.prepare("SELECT value FROM meta WHERE id='share-origin'").get()?.value;
    if (native && !(page && origin)) {
      db.prepare(
        "INSERT OR IGNORE INTO outbox(id,channel,text,created) VALUES(?,?,?,?)",
      ).run(out, channel, file.name, Date.now());
      db.prepare("INSERT OR IGNORE INTO result_delivery VALUES(?,?)").run(
        out,
        id,
      );
    }
    if (
      channel === "whatsapp" &&
      /\.md(?:own)?$|\.markdown$/i.test(file.name)
    ) {
      const markdown = file.bytes.toString("utf8").trim();
      if (markdown) {
        const excerpt = Array.from(markdown);
        const preview =
          excerpt.length <= 4000
            ? markdown
            : excerpt
                .slice(0, 1100)
                .join("")
                .replace(/\s+\S*$/, "") + "…\n\nThe file has the full text.";
        notice(db, "result:preview:" + out, channel, preview);
      }
    }
    if (page || !native) {
      if (origin) {
        db.prepare(
          "UPDATE result_files SET token=COALESCE(token,?) WHERE id=?",
        ).run(randomBytes(24).toString("hex"), id);
        const token = db
          .prepare("SELECT token FROM result_files WHERE id=?")
          .get(id).token;
        const linkID = out + ":link";
        notice(db, linkID, channel, file.name + "\n" + origin + "/p/" + token);
        if (channel === "whatsapp" && !cfg.whatsappSelfChat && !page) {
          db.prepare("INSERT OR IGNORE INTO result_delivery VALUES(?,?)").run(
            linkID,
            id,
          );
        }
      } else {
        notice(
          db,
          out + ":link",
          channel,
          native
            ? "I’ve attached " +
                file.name +
                ". A public page link is unavailable right now."
            : file.name +
                " is available in the Kageha chat. This channel has no file link configured.",
        );
      }
    }
  }
}

export function queueSavedDraftSlides(db, source, channel, request, cfg, notice) {
  if (!source.frames.length || source.frames.some(frame=>!frame?.bytes.length)) return false;
  const sourceFiles = db.prepare("SELECT id,name FROM result_files WHERE task=? AND hash=? AND mime=? ORDER BY rowid");
  const used = new Set();
  const prefix = `${source.sourceTask}:`;
  const files = source.frames.map(({index,name,mime,sha256,bytes})=>{
    const original = sourceFiles.all(source.sourceTask,sha256,mime).find(file=>file.id.startsWith(prefix) && !used.has(file.id));
    if (original) used.add(original.id);
    const ref = original ? original.id.slice(prefix.length) : `artifacts/saved-instagram/${source.draftId}/${index+1}-${sha256}`;
    return {name:original?.name || name,mime,hash:sha256,bytes,ref};
  });
  db.prepare("INSERT INTO result_requests(id,task,channel,state) VALUES(?,?,?,'done')").run(request,source.sourceTask,channel);
  db.prepare("INSERT INTO result_request_scopes VALUES(?,'saved-draft-slides',NULL)").run(request);
  const carrier = cfg.hosted && channel === "imessage";
  const before = carrier && db.prepare("SELECT coalesce(max(rowid),0) AS id FROM outbox").get().id;
  queueResults(db,source.sourceTask,channel,files,"resend:"+request,cfg,notice);
  if (source.caption?.trim()) notice(db,"caption:"+request,channel,source.caption);
  if (carrier) {
    const positions = new Map(files.map((file,index)=>[`resend:${request}:${file.ref}`,index+1]));
    const insert = db.prepare("INSERT INTO instagram_slide_deliveries VALUES(?,?,?,?,?)");
    // notice may split a caption. Record the IDs created by this request, without inferring membership from an ID prefix.
    for (const {id} of db.prepare("SELECT id FROM outbox WHERE rowid>? AND channel=? ORDER BY rowid").all(before,channel))
      insert.run(id,request,source.draftId,source.version,positions.get(id) ?? null);
  }
  return true;
}

export function ownerFileLink(id,token,expires=Math.floor(Date.now()/1000)+7*86400) {
  const payload=Buffer.from(id).toString("base64url")+"."+expires;
  return payload+"."+createHmac("sha256",token).update(payload).digest("hex");
}
export function ownerFileId(link,token) {
  const [encoded,expires,mac]=String(link).split(".");
  const id=Buffer.from(encoded,"base64url").toString();
  if (!/^[A-Za-z0-9_-]{1,4096}$/.test(encoded) || !/^\d{10}$/.test(expires) || !/^[a-f0-9]{64}$/.test(mac) ||
      !timingSafeEqual(Buffer.from(ownerFileLink(id,token,expires).split(".").at(-1)),Buffer.from(mac)) || Buffer.from(id).toString("base64url")!==encoded ||
      link !== encoded+"."+expires+"."+mac) throw Object.assign(Error("File unavailable"),{status:404});
  if (Number(expires)<=Date.now()/1000) throw Object.assign(Error("File link expired"),{status:410});
  return id;
}
export function attachment(db, delivery) {
  return db
    .prepare(
      `SELECT f.name,f.mime,b.bytes FROM result_delivery d JOIN result_files f ON f.id=d.file
    JOIN result_bytes b ON b.hash=f.hash WHERE d.id=?`,
    )
    .get(delivery);
}

// This listener has no access routes to the agent, its sessions, or the control API.
export function pageServer(db) {
  return http.createServer((req, res) => {
    const token = /^\/p\/([a-f0-9]{48})$/.exec(req.url)?.[1];
    const file =
      token &&
      ["GET", "HEAD"].includes(req.method) &&
      db
        .prepare(
          "SELECT name,mime,bytes FROM result_files JOIN result_bytes USING(hash) WHERE token=?",
        )
        .get(token);
    if (!file) {
      res.writeHead(404);
      res.end();
      return;
    }
    res.writeHead(200, {
      "Content-Type":
        file.mime + (file.mime.startsWith("text/") ? "; charset=utf-8" : ""),
      "Content-Length": file.bytes.length,
      "Cache-Control": "private, no-store",
      "X-Robots-Tag": "noindex, nofollow",
      "Referrer-Policy": "no-referrer",
      "X-Content-Type-Options": "nosniff",
      "Content-Security-Policy":
        "sandbox allow-scripts; default-src 'none'; img-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'",
      "Content-Disposition":
        (file.mime === "text/html" ? "inline" : "attachment") +
        "; filename*=UTF-8''" +
        encodeURIComponent(file.name),
    });
    res.end(req.method === "HEAD" ? undefined : file.bytes);
  });
}

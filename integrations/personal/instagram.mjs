import { createCipheriv, createDecipheriv, createHash, hkdfSync, randomBytes, randomUUID } from "node:crypto";

import { instagramDraftId, instagramFiles, instagramJpegs, instagramStagingLineage, screenshotCaptionMatch } from "./instagram-assets.mjs";
import { mediaLimit } from "./message-media.mjs";

const graph = "https://graph.facebook.com";
const basic = "instagram_basic";
const publishing = "instagram_content_publish";
const fail = (message, status = 400) => Object.assign(Error(message), { status });
const hash = value => createHash("sha256").update(value).digest("hex");
const decimal = value => typeof value === "string" && /^\d{1,32}$/.test(value);
const accountName = /^[a-z0-9_.]{1,30}$/i;
const permalink = value => {
  const match = /^https:\/\/(?:www\.)?instagram\.com\/(p|reel)\/([\w-]+)\/?(?:[?#].*)?$/i.exec(value || "");
  return match ? "https://www.instagram.com/" + match[1].toLowerCase() + "/" + match[2] + "/" : null;
};
const mediaLinkLifetime = 15 * 60_000;
const processingWindow = 10 * 60_000;
const pollDelay = 60_000;
const activeDraft = draft => ["queued","publishing","checking"].includes(draft.state);
const reviewPath = id => "/personal/#instagram=" + id;
const draftVersion = draft => draft.version ?? draft.id;
const usable = (account, now) => account && (account.expires === null || account.expires > now);
const pngSignature = Buffer.from("89504e470d0a1a0a", "hex");

function frozenImageMime(bytes) {
  if (!bytes || bytes.length < 12) return null;
  if (bytes.subarray(0,8).equals(pngSignature)) return "image/png";
  if (bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff &&
      bytes.at(-2) === 0xff && bytes.at(-1) === 0xd9) return "image/jpeg";
  if (bytes.toString("ascii",0,4) === "RIFF" && bytes.toString("ascii",8,12) === "WEBP") return "image/webp";
  return null;
}

export function instagramDesk(db, origin, masterKey, { request = fetch, now = Date.now, suggested = {}, notify = () => {} } = {}) {
  if (!Buffer.isBuffer(masterKey) || masterKey.length !== 32)
    throw Error("Invalid Personal credential key");
  const callback = new URL("/api/integrations/instagram/callback", origin).href;
  if (!callback.startsWith("https://")) throw Error("Instagram requires an HTTPS callback");
  const key = hkdfSync("sha256", masterKey, Buffer.alloc(0), "Kageha Personal Instagram credentials", 32);
  db.exec("CREATE TABLE IF NOT EXISTS instagram_private(id INTEGER PRIMARY KEY CHECK(id=1), value BLOB NOT NULL)");
  db.exec(`CREATE TABLE IF NOT EXISTS instagram_prepared(
    draft TEXT NOT NULL, position INTEGER NOT NULL, bytes BLOB NOT NULL,
    PRIMARY KEY(draft,position))`);
  const media = db.prepare("SELECT bytes FROM instagram_prepared WHERE draft=? AND position=?");
  const read = db.prepare("SELECT value FROM instagram_private WHERE id=1");
  const write = db.prepare("INSERT OR REPLACE INTO instagram_private VALUES(1,?)");
  let busy = false;
  const review = id => new URL(reviewPath(id),origin).href;

  function load() {
    const row = read.get();
    if (!row) return { drafts: [] };
    const blob = Buffer.from(row.value);
    const cipher = createDecipheriv("aes-256-gcm", key, blob.subarray(0, 12));
    cipher.setAuthTag(blob.subarray(12, 28));
    return JSON.parse(Buffer.concat([cipher.update(blob.subarray(28)), cipher.final()]));
  }

  function save(data) {
    const iv = randomBytes(12);
    const cipher = createCipheriv("aes-256-gcm", key, iv);
    const bytes = Buffer.concat([cipher.update(JSON.stringify(data)), cipher.final()]);
    write.run(Buffer.concat([iv, cipher.getAuthTag(), bytes]));
  }

  function status(data) {
    const account = data.account;
    return {
      configured: !!data.app,
      appId: data.app?.id ?? suggested.appId,
      callback,
      configId: data.app?.configId ?? suggested.configId,
      connected: !!usable(account, now()),
      username: account?.username,
      canPublish: account?.scopes.includes(publishing) ?? false,
      drafts: account ? data.drafts.filter(d => d.account === account.id).map(d => ({
        id: d.id, caption: d.caption, photos: d.photos, state: d.state === "sending" ? "uncertain" : d.state,
        version: draftVersion(d), managed: !!d.files, mediaId: d.mediaId, permalink: d.permalink,
        detail: d.detail,
      })) : [],
    };
  }

  const sourceScope = () => db.prepare(`SELECT run.work,run.revision<w.revision AS stale
    FROM personal_work_runs run JOIN personal_work w ON w.id=run.work WHERE run.task=?`);

  function draftReview(draft, account, source) {
    const scope = source.get(draft.source ?? draft.task ?? null);
    const recovery = draft.stagingRecovery && instagramStagingLineage(db,draft.source,true)?.stagingRecovery;
    return {id:draft.id,caption:draft.caption,state:draft.state === "sending" ? "uncertain" : draft.state,
      username:account.username,count:draft.photos.length,review:review(draft.id),version:draftVersion(draft),
      ...(scope && {work:scope.work,stale:!!scope.stale && (!recovery || recovery !== draft.stagingRecovery)}),
      ...(draft.permalink && {permalink:draft.permalink}),...(draft.detail && {detail:draft.detail})};
  }

  function lookup({id,query,work} = {}) {
    if (id != null && (typeof id !== "string" || !instagramDraftId.test(id)))
      throw fail("Use the ID from the saved Instagram draft.");
    if (query != null && (typeof query !== "string" || query.length > 2200))
      throw fail("Use a saved Instagram caption or a short phrase from it.");
    const data = load();
    if (!data.account) return {drafts:[],total:0};
    const normalize = value => value.normalize("NFC").trim().replace(/\s+/g," ").replace(/[‘’]/g,"'").toLowerCase();
    const wanted = typeof query === "string" ? normalize(query) : "";
    let drafts = data.drafts.filter(draft => draft.account === data.account.id);
    if (id) drafts = drafts.filter(draft => draft.id === id.toLowerCase());
    else if (wanted) {
      const exact = drafts.filter(draft => normalize(draft.caption) === wanted);
      drafts = exact.length ? exact : wanted.length >= 4
        ? drafts.filter(draft => normalize(draft.caption).includes(wanted)) : [];
    } else if (Number.isSafeInteger(work)) {
      const belongs = db.prepare("SELECT 1 FROM personal_work_runs WHERE task IN (?,?) AND work=?");
      drafts = drafts.filter(draft => belongs.get(draft.source ?? null,draft.task ?? null,work));
    }
    const source = sourceScope();
    return {total:drafts.length,drafts:drafts.slice(0,8).map(draft => draftReview(draft,data.account,source))};
  }

  function identifyScreenshot(lines) {
    const data = load();
    if (!data.account) return null;
    const draft = screenshotCaptionMatch(data.drafts.filter(draft => draft.account === data.account.id), lines);
    return draft ? draftReview(draft,data.account,sourceScope()) : null;
  }

  function managedSource(draft, channel) {
    if (!Number.isSafeInteger(draft.source) || draft.source <= 0) return null;
    const source = db.prepare(`SELECT t.id AS sourceTask,t.session,t.channel,r.work,r.revision AS sourceRevision,
      CASE WHEN f.verification='verified' THEN substr(t.progress,1,4000) END AS sourceText
      FROM tasks t JOIN personal_work_runs r ON r.task=t.id JOIN personal_work w ON w.id=r.work AND w.revision>=r.revision
      LEFT JOIN personal_final f ON f.task=t.id WHERE t.id=?`).get(draft.source);
    if (!source || typeof source.session !== "string" || !source.session.trim() ||
        !Number.isSafeInteger(source.work) || source.work <= 0 || !Number.isSafeInteger(source.sourceRevision) || source.sourceRevision <= 0 ||
        (channel && (source.channel !== channel || draft.channel !== channel))) return null;
    return source;
  }

  // Local routing metadata only. The public desk lookup never includes task history.
  function motionLookup({id,channel} = {}) {
    if (id != null && (typeof id !== "string" || !instagramDraftId.test(id))) return {drafts:[],total:0};
    const data = load();
    if (!data.account) return {drafts:[],total:0};
    const scope = sourceScope();
    const drafts = data.drafts.filter(draft=>draft.account === data.account.id && (id == null || draft.id === id.toLowerCase()))
      .slice(0,30).map(draft=>{
        const source = managedSource(draft,channel);
        return {...draftReview(draft,data.account,scope),
          ...(source && {sourceTask:source.sourceTask,sourceText:source.sourceText || ""})};
      });
    return {drafts,total:drafts.length};
  }

  function motionSource({id,version,channel} = {}) {
    if (typeof id !== "string" || !instagramDraftId.test(id) || typeof version !== "string" || !version || !channel)
      return null;
    const data = load();
    if (!data.account) return null;
    const draft = data.drafts.find(item=>item.id === id.toLowerCase() && item.account === data.account.id);
    if (!draft || draftVersion(draft) !== version) return null;
    const base = {draftId:draft.id,version};
    if (!Array.isArray(draft.files))
      return {...base,problem:"This Instagram draft has photo links. Send the original slide images to use it as a video reference."};
    if (draft.channel !== channel) return null;
    const source = managedSource(draft,channel);
    if (!source || !draft.files.length || draft.files.length > 10 || draft.photos?.length !== draft.files.length)
      return {...base,problem:"I couldn’t verify the saved scene images for this Instagram draft. Send the original slides to continue."};
    const original = db.prepare("SELECT bytes FROM result_bytes WHERE hash=? AND length(bytes) BETWEEN 1 AND ?");
    const prepared = db.prepare("SELECT bytes FROM instagram_prepared WHERE draft=? AND position=? AND length(bytes) BETWEEN 1 AND ?");
    const frames = draft.files.map((digest,index)=>{
      const saved = typeof digest === "string" && /^[a-f0-9]{64}$/.test(digest) && original.get(digest,mediaLimit)?.bytes;
      let bytes = saved && Buffer.from(saved);
      let mime = bytes && hash(bytes) === digest && frozenImageMime(bytes);
      let sha256 = digest;
      if (!mime) {
        if (draft.photos[index] !== "/api/personal/instagram-preview/" + draft.id + "/" + index) return null;
        const preview = prepared.get(draft.id,index,mediaLimit)?.bytes;
        bytes = preview && Buffer.from(preview);
        if (frozenImageMime(bytes) !== "image/jpeg") return null;
        sha256 = hash(bytes);
        if (draft.preparedHashes && draft.preparedHashes[index] !== sha256) return null;
        mime = "image/jpeg";
      }
      const extension = mime === "image/jpeg" ? "jpg" : mime.slice("image/".length);
      return {index,name:`instagram-slide-${index+1}.${extension}`,mime,sha256,size:bytes.length,bytes};
    });
    return {...base,sourceTask:source.sourceTask,sourceRevision:source.sourceRevision,work:source.work,session:source.session,
      caption:draft.caption,frames};
  }

  async function meta(url, options = {}) {
    try {
      const response = await request(url, { ...options, redirect:"error", signal:AbortSignal.timeout(8000) });
      const result = await response.json();
      if (!response.ok || result.error) throw Error("Instagram returned an error");
      return result;
    } catch {
      // Provider errors can contain request fields, media links and tokens.
      throw fail("Instagram could not complete the request. Check your app setup and account permissions.", 502);
    }
  }

  function call(data, path, fields = {}, method = "GET") {
    const url = new URL(graph + "/" + data.app.version + "/" + path);
    if (method === "GET") for (const [name, value] of Object.entries(fields)) url.searchParams.set(name, value);
    return meta(url, {
      method,
      headers:{authorization:"Bearer " + data.account.token, ...(method === "POST" ? {"content-type":"application/json"} : {})},
      ...(method === "POST" ? {body:JSON.stringify(fields)} : {}),
    });
  }

  function requireAccount(data) {
    if (!usable(data.account, now())) throw fail("Connect Instagram in Settings first.", 409);
  }

  async function finish(data, v) {
    if (typeof v.state !== "string" || !/^[\w-]{43}$/.test(v.state) ||
        !data.pending || data.pending.expires <= now() || data.pending.hash !== hash(v.state))
      throw fail("Instagram sign-in expired. Start again in Settings.");
    delete data.pending;
    save(data);
    if (typeof v.code !== "string" || !v.code || v.code.length > 2048)
      throw fail("Instagram sign-in did not complete.");
    const exchange = new URL("/" + data.app.version + "/oauth/access_token", graph);
    exchange.search = new URLSearchParams({client_id:data.app.id,client_secret:data.app.secret,redirect_uri:callback,code:v.code});
    const {access_token:token} = await meta(exchange);
    if (typeof token !== "string" || !token) throw fail("Meta did not issue an access token.", 502);
    const debug = new URL("/" + data.app.version + "/debug_token", graph);
    debug.searchParams.set("input_token", token);
    const grant = (await meta(debug,{headers:{authorization:"Bearer " + data.app.id + "|" + data.app.secret}})).data;
    if (!grant?.is_valid || String(grant.app_id) !== data.app.id || !grant.scopes?.includes(basic))
      throw fail("Meta did not grant read access to this Instagram connection.", 409);
    const next = {...data,account:{token}};
    const portfolio = await call(next, "me", {fields:"client_business_id"});
    const business = String(portfolio.client_business_id || "");
    if (!decimal(business)) throw fail("Meta did not return a business portfolio for this connection.", 409);
    const assigned = await call(next, "me/assigned_instagram_accounts", {fields:"id,username",limit:"100"});
    const matches = (assigned.data || []).filter(row => decimal(row.id) && accountName.test(row.username || "") &&
      (!data.app.username || row.username.toLowerCase() === data.app.username.toLowerCase()));
    if (matches.length !== 1 || (!data.app.username && assigned.paging?.next))
      throw fail("Share exactly one Instagram professional account, or set its username in Kageha before connecting.", 409);
    const {id, username} = matches[0];
    const restricted = grant.granular_scopes?.filter(p => p.scope === publishing && p.target_ids?.length);
    const scopes = [basic];
    if (grant.scopes.includes(publishing) && (!restricted?.length || restricted.some(p => p.target_ids.includes(id))))
      scopes.push(publishing);
    const expiries = [grant.expires_at,grant.data_access_expires_at].filter(value => Number.isSafeInteger(value) && value > 0);
    data.account = {id,username,business,token,scopes,expires:expiries.length ? Math.min(...expiries) * 1000 : null};
    const profile = await call(data, id, {fields:"username,media_count"});
    if (profile.username?.toLowerCase() !== username.toLowerCase())
      throw fail("Meta returned a different Instagram profile.", 409);
    save(data);
    return status(data);
  }

  function createDraft(data, v, requestKey, task) {
    requireAccount(data);
    const receipt = draft => ({id:draft.id,username:data.account.username,review:review(draft.id)});
    if (requestKey) {
      const duplicate = data.drafts.find(d => d.account === data.account.id && d.requestKey === requestKey);
      if (duplicate) return receipt(duplicate);
    }
    if (typeof v.caption !== "string" || [...v.caption].length > 2200 ||
        !Array.isArray(v.photos) || !v.photos.length || v.photos.length > 10)
      throw fail("Use one to ten photo URLs and a caption up to 2,200 characters.");
    const photos = v.photos.map(value => {
      let url;
      try { url = new URL(typeof value === "string" && value.length <= 2000 ? value : ""); }
      catch { throw fail("Enter public HTTPS photo URLs."); }
      if (url.protocol !== "https:" || url.username || url.password || url.hash ||
          !url.hostname.includes(".") || /^\d+\./.test(url.hostname) || /\.(?:local|internal|localhost)$/i.test(url.hostname))
        throw fail("Enter public HTTPS photo URLs without credentials.");
      return url.href;
    });
    const draft = {id:randomUUID(),account:data.account.id,caption:v.caption,photos,state:"draft",children:[],requestKey,
      ...(Number.isSafeInteger(task) && {task})};
    data.drafts.unshift(draft);
    if (data.drafts.length > 30)
      throw fail("This pilot can hold 30 Instagram drafts. Discard a draft before adding another.", 409);
    save(data);
    return requestKey ? receipt(draft) : status(data);
  }

  async function verify(data, v) {
    requireAccount(data);
    const target = permalink(v.link);
    const caption = value => typeof value === "string" ? value.normalize("NFC").replace(/\s+/g," ").trim() : "";
    const expected = caption(v.caption);
    if (!target && (!expected || !Number.isFinite(v.after))) return {state:"unverified"};
    const found = await call(data,data.account.id + "/media",{fields:"id,permalink,caption,timestamp",limit:"25"});
    const matches = (Array.isArray(found.data) ? found.data : []).filter(item => decimal(item.id) && permalink(item.permalink) &&
      (target ? permalink(item.permalink) === target : caption(item.caption) === expected && Date.parse(item.timestamp) >= v.after));
    return matches.length === 1
      ? {state:"verified",mediaId:matches[0].id,permalink:permalink(matches[0].permalink)}
      : {state:"unverified"};
  }

  async function stage(data, v) {
    requireAccount(data);
    const saved = instagramFiles(db,v.source);
    if (!saved) throw fail("I couldn’t find all the saved images for this carousel.", 422);
    const receipt = draft => ({
      state:draft.state,id:draft.id,username:data.account.username,count:draft.photos.length,
      review:review(draft.id),permalink:draft.permalink,detail:draft.detail,
      ...(saved.captionMissing && !draft.caption && {captionMissing:true}),
    });
    const identity = hash(JSON.stringify([data.account.id,v.source,saved.files.map(file=>file.hash)]));
    const duplicate = data.drafts.find(d=>d.identity === identity);
    if (duplicate) return receipt(duplicate);
    if (data.drafts.length >= 30)
      throw fail("There are 30 saved Instagram drafts. Discard one in the desk to make room.",409);
    let bytes;
    try { bytes = await instagramJpegs(saved.files); }
    catch { throw fail("I found the saved slides, but couldn’t convert them to Instagram photos.",422); }
    const lineage = v.replyPost ? instagramStagingLineage(db,v.source,true) : {};
    if (!lineage) throw fail("The carousel has changed. Reply to the current slides to prepare that version.",409);
    const id = randomUUID();
    const draft = {id,identity,source:v.source,account:data.account.id,channel:v.channel,
      caption:[...(saved.caption || v.caption || "")].slice(0,2200).join(""),
      photos:bytes.map((_,i) => "/api/personal/instagram-preview/" + id + "/" + i),
      files:saved.files.map(file=>file.hash),preparedHashes:bytes.map(hash),version:randomUUID(),state:"draft",children:[],...lineage};
    db.exec("BEGIN IMMEDIATE");
    try {
      const put = db.prepare("INSERT INTO instagram_prepared VALUES(?,?,?)");
      bytes.forEach((value,i) => put.run(id,i,value));
      data.drafts.unshift(draft);
      save(data);
      db.exec("COMMIT");
    } catch (error) {
      db.exec("ROLLBACK");
      throw error;
    }
    return receipt(draft);
  }

  function approve(data, v, slot) {
    const draft = data.drafts.find(d=>d.id === v.id && d.account === data.account?.id);
    if (!draft || v.approve !== true || draftVersion(draft) !== v.version)
      throw fail("Review the current draft before publishing.",409);
    if (activeDraft(draft) || draft.state === "published") return status(data);
    if (!["draft","processing"].includes(draft.state))
      throw fail("Check Instagram for the previous attempt before publishing again.",409);
    if (!usable(data.account,now()) || !data.account.scopes.includes(publishing))
      throw fail("Reconnect and grant Instagram publishing access first.",409);
    const lineage = draft.source && instagramStagingLineage(db,draft.source,!!draft.stagingRecovery);
    if (draft.source && (!lineage || lineage.stagingRecovery !== draft.stagingRecovery))
      throw fail("The carousel has changed. Ask me to prepare the current version.",409);
    if (draft.files && !/^[a-zA-Z0-9_-]{1,96}$/.test(slot || ""))
      throw fail("Instagram media sharing is unavailable on this desk.",409);
    Object.assign(draft,{slot,approved:now(),next:now(),state:"queued",checks:0});
    save(data);
    return status(data);
  }

  function stop(draft, state, detail) {
    Object.assign(draft,{state,detail});
    delete draft.links;
    delete draft.pendingWrite;
  }

  async function advanceDraft(data,draft) {
    const account = data.account;
    const collection = account.id + "/media";
    const confirmed = async () => {
      const found = await call(data,collection,{fields:"id,permalink",limit:"25"});
      const link = permalink(found.data?.find(item=>item.id === draft.mediaId)?.permalink);
      if (link) {
        draft.permalink = link;
        stop(draft,"published");
      } else {
        draft.state = "checking";
        draft.next = now()+pollDelay;
      }
    };
    if (draft.pendingWrite) {
      // A crash or lost response after a write cannot authorize a second post.
      if (draft.pendingWrite !== "publish") {
        stop(draft,"failed","Instagram didn’t confirm that it received the photos. Open the draft to try again.");
        return;
      }
      const checked = await call(data,draft.container,{fields:"status_code"});
      if (checked.status_code === "PUBLISHED") {
        // Meta can confirm this exact container without returning a media ID.
        // Keep that fact, but never guess a permalink from neighboring posts.
        draft.state = "checking";
        draft.detail = "Instagram confirmed it published the carousel. I couldn’t verify its link.";
        draft.next = now()+pollDelay;
      } else if (["ERROR","EXPIRED"].includes(checked.status_code)) {
        stop(draft,"failed","Instagram rejected this carousel. Open the draft to review it.");
      } else {
        draft.state = "checking";
        draft.next = now()+pollDelay;
      }
      return;
    }
    if (draft.mediaId) return confirmed();
    const write = async (step,path,fields,keep) => {
      draft.state = "publishing";
      draft.pendingWrite = step;
      save(data);
      const result = await call(data,path,fields,"POST");
      if (!decimal(String(result.id || ""))) throw fail("Instagram did not return a receipt.",502);
      keep(String(result.id));
      delete draft.pendingWrite;
    };
    if (!draft.container) {
      if (draft.files && !draft.links)
        draft.links = {expires:now()+mediaLinkLifetime,tokens:draft.photos.map(()=>randomBytes(32).toString("base64url"))};
      const imageUrl = i => draft.links
        ? new URL("/api/personal/instagram-media/" + draft.slot + "/" + draft.links.tokens[i] + ".jpg",origin).href
        : draft.photos[i];
      if (draft.photos.length === 1)
        return write("container",collection,{image_url:imageUrl(0),caption:draft.caption}, id=>{draft.container=id;});
      if (draft.children.length < draft.photos.length)
        return write("child",collection,{image_url:imageUrl(draft.children.length),is_carousel_item:true},
          id=>draft.children.push(id));
      return write("container",collection,{media_type:"CAROUSEL",children:draft.children.join(","),caption:draft.caption},
        id=>{draft.container=id;});
    }
    const checked = await call(data,draft.container,{fields:"status_code"});
    if (checked.status_code === "IN_PROGRESS") {
      draft.next = now()+pollDelay;
      return;
    }
    if (checked.status_code !== "FINISHED") {
      stop(draft,"failed","Instagram couldn’t process this carousel. Open the draft to review it.");
      return;
    }
    return write("publish",account.id+"/media_publish",{creation_id:draft.container},id=>{draft.mediaId=id;});
  }

  async function tick() {
    if (busy) return;
    busy = true;
    try {
      const data = load();
      const draft = data.drafts.find(d=>activeDraft(d) && d.next <= now());
      if (draft) {
        if (!usable(data.account,now()) || data.account.id !== draft.account || !data.account.scopes.includes(publishing)) {
          stop(draft,draft.pendingWrite === "publish" || draft.mediaId ? "uncertain" : "failed",
            "Reconnect Instagram to check this draft.");
        } else if (now()-draft.approved >= processingWindow || draft.checks >= 5) {
          const possiblePost = draft.pendingWrite === "publish" || !!draft.mediaId;
          stop(draft,possiblePost ? "uncertain" : "failed",draft.detail || (possiblePost
            ? "Instagram hasn’t confirmed a link for this post yet. Check its status before trying again."
            : "Instagram took too long to prepare the photos. Open the draft to try again."));
        } else {
          try { await advanceDraft(data,draft); }
          catch {
            draft.next = now()+pollDelay;
            draft.state = "checking";
          }
          if (draft.next > now()) draft.checks++;
        }
        save(data);
      }
      for (const item of data.drafts.filter(d=>d.channel && ["published","failed","uncertain"].includes(d.state))) {
        const text = item.permalink ? "Published to Instagram. " + item.permalink
          : item.detail + " " + new URL(reviewPath(item.id),origin).href;
        notify("instagram:" + item.id + ":" + item.version + ":" + item.state,item.channel,text,item);
      }
    } finally { busy = false; }
  }

  function file(v, publicMedia) {
    const data = load();
    let draft, index;
    if (publicMedia) {
      if (!/^[a-zA-Z0-9_-]{43}$/.test(v.token || "")) return null;
      draft = data.drafts.find(d=>d.account === data.account?.id && activeDraft(d) &&
        d.links?.expires > now() && d.links.tokens.includes(v.token));
      index = draft?.links.tokens.indexOf(v.token);
    } else {
      if (!Number.isInteger(v.index) || v.index < 0 || v.index >= 10) return null;
      draft = data.drafts.find(d=>d.account === data.account?.id && d.id === v.id && d.files);
      index = v.index;
    }
    return draft && media.get(draft.id,index)?.bytes;
  }

  async function handle(v, requestKey, context = {}) {
    if (v.op === "instagram_status") return status(load());
    if (v.op === "instagram_lookup") return lookup(v);
    if (busy) throw Object.assign(fail("Another Instagram request is running.",409),{retryable:true});
    busy = true;
    try {
      const data = load();
      switch (v.op) {
        case "instagram_setup": {
          const username = typeof v.username === "string" ? v.username.trim().replace(/^@/, "") : "";
          if (!decimal(v.appId) || !decimal(v.configId) || typeof v.appSecret !== "string" || !/^[a-z0-9]{16,128}$/i.test(v.appSecret) ||
              !/^v\d{1,2}\.0$/.test(v.version || "") || (username && !accountName.test(username)))
            throw fail("Enter the Meta app ID, configuration ID, app secret and Graph API version.");
          if (data.account) throw fail("Disconnect Instagram before changing app credentials.", 409);
          data.app = {id:v.appId,configId:v.configId,secret:v.appSecret,version:v.version,username};
          delete data.pending;
          save(data);
          return status(data);
        }
        case "instagram_connect": {
          if (!data.app) throw fail("Save the Instagram app setup first.", 409);
          const state = randomBytes(32).toString("base64url");
          data.pending = {hash:hash(state),expires:now()+600000};
          save(data);
          const url = new URL("https://www.facebook.com/dialog/oauth");
          url.search = new URLSearchParams({client_id:data.app.id,config_id:data.app.configId,
            redirect_uri:callback,response_type:"code",state,prompt:"login",display:"popup",override_default_response_type:"true"});
          return {url:url.href,state};
        }
        case "instagram_callback": return await finish(data, v);
        case "instagram_verify": return await verify(data,v);
        case "instagram_profile": {
          requireAccount(data);
          const profile = await call(data, data.account.id, {fields:"username,media_count"});
          if (!accountName.test(profile.username || "")) throw fail("Meta did not return a profile.", 502);
          return {...status(data),username:profile.username,mediaCount:profile.media_count};
        }
        case "instagram_disconnect":
          delete data.account;
          delete data.pending;
          save(data);
          return status(data);
        case "instagram_draft": return createDraft(data, v, requestKey, context.internal ? context.task : undefined);
        case "instagram_stage": {
          if (!context.internal) throw fail("Use a saved carousel from your conversation.",403);
          return await stage(data,v);
        }
        case "instagram_edit": {
          const draft = data.drafts.find(d=>d.id === v.id && d.account === data.account?.id);
          if (!draft || draft.state !== "draft" || draftVersion(draft) !== v.version ||
              draft.pendingWrite || draft.mediaId || draft.permalink)
            throw fail("Open the current draft to edit the caption.",409);
          if (typeof v.caption !== "string" || [...v.caption].length > 2200)
            throw fail("Use a caption up to 2,200 characters.");
          const source = context.internal ? sourceScope() : undefined;
          if (draft.caption !== v.caption) {
            draft.caption = v.caption;
            draft.version = randomUUID();
            save(data);
          }
          return source ? draftReview(draft,data.account,source) : status(data);
        }
        case "instagram_retry": {
          const draft = data.drafts.find(d=>d.id === v.id && d.account === data.account?.id);
          if (!draft || draft.state !== "failed" || draft.mediaId || draft.permalink)
            throw fail("Check the existing post before trying again.",409);
          Object.assign(draft,{state:"draft",version:randomUUID(),children:[]});
          for (const key of ["detail","container","approved","next","slot","checks"]) delete draft[key];
          save(data);
          return status(data);
        }
        case "instagram_discard": {
          const prior = data.drafts.find(d => d.id === v.id && d.account === data.account?.id);
          if (!prior || !["draft","processing"].includes(prior.state)) throw fail("This draft cannot be discarded.", 409);
          data.drafts = data.drafts.filter(d => d !== prior);
          db.exec("BEGIN IMMEDIATE");
          try {
            db.prepare("DELETE FROM instagram_prepared WHERE draft=?").run(prior.id);
            save(data);
            db.exec("COMMIT");
          } catch (error) {
            db.exec("ROLLBACK");
            throw error;
          }
          return status(data);
        }
        case "instagram_publish": return approve(data, v, context.slot);
        default: throw fail("Unknown Instagram action", 404);
      }
    } finally { busy = false; }
  };
  return Object.assign(handle,{tick,file,lookup,identifyScreenshot,motionLookup,motionSource});
}

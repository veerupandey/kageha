// Each private gateway owns one verified phone and one SQLite journal.
import ICAL from "ical.js";
import moment from "moment-timezone";
import { atomic, notice } from "./assistant.mjs";

const minute = 60000;
const day = 24 * 60 * minute;
const gmailWindow = 7 * 86400;
const gmailOverlap = 120;
const address = /^[a-z0-9._+-]+@[a-z0-9.-]+$/i;
const preparationRequest = /\b(?:what (?:(?:should|do|must|can|will) )?(?:i|we) (?:(?:need|have) to )?(?:bring|prepare|take|know)|how (?:should|do) (?:i|we) prepare|(?:prep(?:aration)?|packing) (?:list|checklist|instructions)|(?:make|build|create|give|send|write|prepare)\b[^.!?\n]{0,50}\bchecklist|(?:read|review|summarize|explain)\b[^.!?\n]{0,50}\b(?:document|attachment|instructions|prep(?:aration)?))\b/i;
const explicitReminder = /\b(?:remind me|(?:send|text) me (?:a|one) reminder)\b/i;
const appointmentType = /\b(?:appointment|consultation|visit|check-?up|interview|meeting|event|reservation|invitation)\b/i;
const invalidReminderAmount = /(?:[-−]\s*\d+|\d+[.,]\d+)\s+(?:minutes?|hours?|days?)\s+(?:before|ahead|earlier)\b/i;
const gmailMessageId = value => typeof value === "string" && /^[a-z0-9_-]{1,256}$/i.test(value);
const gmailLink = id => "https://mail.google.com/mail/u/0/#all/" + id;
const gmailAuthority = value => typeof value === "string" && /^[a-z0-9_:-]{1,512}$/i.test(value);
const mailAuthorityChanged = () => Object.assign(Error("The Gmail authorization changed while reading invitations"),
  {status:409,mailAuthorityChanged:true});
const calendarBinding = binding => typeof binding?.authorizationId === "string" &&
  !!binding.authorizationId.trim() && binding.authorizationId.length <= 256 && !/\p{Cc}/u.test(binding.authorizationId) &&
  typeof binding.id === "string" && /^[a-z0-9_-]{1,1024}$/i.test(binding.id);
const eventKey = event => JSON.stringify([event.organizer,event.uid]);
const eventWords = text => " " + text.toLowerCase().normalize("NFKC").replace(/[^\p{L}\p{N}]+/gu," ").trim() + " ";
const genericEventTitle = /^\s*(?:your event|(?:my |your |the )?(?:appointment|event|meeting|visit|invitation))\s*$/i;
const genericDescriptor = /^(?:(?:my|our|the|this|that|a|an|next|last|same|current|upcoming|scheduled|booked|confirmed)\s*)*$/i;
const invitationFile = file => /\.ics$/i.test(file.name) || file.mime === "text/calendar";
const invitationName = file => file.name.replace(/[\u0000-\u001f\u007f-\u009f]/g," ").trim().slice(0,160) || "invitation.ics";

function mergePreparationSource(previous, candidate) {
  if (!candidate || previous && previous.revision > candidate.revision) return previous;
  if (!previous || previous.revision < candidate.revision) return candidate;
  if (previous.ambiguous || previous.id === candidate.id) return previous;
  return {ambiguous:true,revision:previous.revision};
}

function preparationObservation({event,id,preparationAttachment}) {
  if (preparationAttachment !== true || event.cancelled) return null;
  return event.ambiguity ? {ambiguous:true,revision:event.rev} : {id,revision:event.rev};
}

function calendar(bytes, sender) {
  if (!bytes.length || bytes.length > 262144) return null;
  try {
    const cal = new ICAL.Component(ICAL.parse(bytes.toString("utf8")));
    const items = cal.getAllSubcomponents("vevent");
    if (cal.name !== "vcalendar" || items.length !== 1) return null;
    const item = items[0], method = String(cal.getFirstPropertyValue("method") || "").toUpperCase();
    if (!["", "REQUEST", "PUBLISH", "CANCEL"].includes(method)) return null;
    const organizer = String(item.getFirstPropertyValue("organizer") || "").replace(/^mailto:/i, "").toLowerCase();
    if (!address.test(organizer) || (sender && organizer !== sender.toLowerCase())) return null;
    const uid = item.getFirstPropertyValue("uid"), rev = item.getFirstPropertyValue("sequence") ?? 0;
    if (typeof uid !== "string" || !uid || uid.length > 450 || !Number.isSafeInteger(rev) || rev < 0) return null;
    const title = String(item.getFirstPropertyValue("summary") || "Your event").replace(/[\r\n]/g, " ").slice(0,160);
    const cancelled = method === "CANCEL" || String(item.getFirstPropertyValue("status")).toUpperCase() === "CANCELLED";
    const prop = item.getFirstProperty("dtstart"), start = prop?.getFirstValue();
    const zone = String(prop?.getParameter("tzid") || start?.zone?.tzid || "");
    let startMs = null, ambiguity = "";
    if (["rrule","rdate","recurrence-id","exdate"].some(k => item.hasProperty(k))) ambiguity = "Which occurrence should I follow? Please send its single-event invitation.";
    else if (!cancelled) {
      if (!start || start.isDate || !moment.tz.zone(zone)) ambiguity = "What start time and timezone did the organizer confirm?";
      else {
        const civil = Date.UTC(start.year,start.month-1,start.day,start.hour,start.minute,start.second);
        const tz = moment.tz.zone(zone);
        const choices = [...new Set(tz.offsets)].map(offset => civil + offset * minute)
          .filter(ms => ms - tz.utcOffset(ms) * minute === civil);
        if (choices.length === 1) startMs = choices[0];
        else ambiguity = "The local start time is ambiguous. Which UTC offset did the organizer confirm?";
      }
    }
    return { uid, organizer, rev, title, zone, startMs, cancelled, ambiguity };
  } catch { return null; }
}

function leads(text) {
  if (!/\b(?:remind me|reminder|follow (?:this|it))\b/i.test(text)) return null;
  const values = [];
  if (/\bat (?:the |its )?start\b/i.test(text)) values.push(0);
  // Treat coordinated durations as a shared "before" clause.
  const expanded = text.replace(/(\b(?:\d{1,4}|one|an?)\s+(?:minutes?|hours?|days?))\s*(?:,\s*(?:and\s+)?|and\s+)(?=(?:\d{1,4}|one|an?)\s+(?:minute|hour|day)s?\s+(?:before|ahead|earlier)\b)/gi,"$1 before and ");
  for (const m of expanded.matchAll(/\b(\d{1,4}|one|an?|the)\s+(minute|hour|day)s?\s+(?:before|ahead|earlier)\b/gi)) {
    const n = Number(m[1]) || (/^\d/.test(m[1]) ? 0 : 1);
    values.push(n * ({minute:1,hour:60,day:1440})[m[2].toLowerCase()]);
  }
  if (/\b(?:don't|do not|except|instead|tomorrow|tonight)\b/i.test(text) || values.some(v=>v>10080)) return [];
  if (!values.length && /^follow (?:this|it)[.!]?$/i.test(text)) values.push(0);
  return [...new Set(values)];
}

export function appointmentPreparationIntent(text) {
  return preparationRequest.test(text) && explicitReminder.test(text) && (appointmentType.test(text) || /#\d+\b/.test(text)) &&
    !invalidReminderAmount.test(text) && !!leads(text)?.length;
}

function appointmentDescriptor(text) {
  const mention=appointmentType.exec(text);
  if (!mention) return "";
  const lead=text.slice(0,mention.index).split(/[.?!,;\n]|\b(?:to|for|at|about|during|before)\b/gi).at(-1).trim();
  const descriptor=lead.replace(/^.*\b(?:my|our|the|this|that|a|an)\s+/i,"");
  if (!genericDescriptor.test(descriptor)) return eventWords(descriptor);
  const after=text.slice(mention.index+mention[0].length);
  const tail=/^\s+(?:with|called|named)\s+(?:(?:my|our|the)\s+)?([^?!,;\n]+?)(?=\s+and\b|[?!,;\n]|$)/i.exec(after)?.[1];
  return tail ? eventWords(tail) : "";
}

export function eventFollows(db, cfg, api) {
  db.exec(`CREATE TABLE IF NOT EXISTS followed_events(
    id INTEGER PRIMARY KEY, organizer TEXT NOT NULL, uid TEXT NOT NULL, state TEXT NOT NULL,
    event TEXT NOT NULL, source TEXT, offsets TEXT NOT NULL, UNIQUE(organizer,uid));
    CREATE TABLE IF NOT EXISTS event_alerts(event INTEGER, offset INTEGER, due INTEGER, rev INTEGER,
      PRIMARY KEY(event,offset));
    CREATE TABLE IF NOT EXISTS event_notices(outbox TEXT PRIMARY KEY,event INTEGER NOT NULL,rev INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS event_sync(id INTEGER PRIMARY KEY CHECK(id=1),cursor INTEGER NOT NULL,outage INTEGER NOT NULL DEFAULT 0);
    INSERT OR IGNORE INTO event_sync VALUES(1,0,0);
    CREATE TABLE IF NOT EXISTS event_sync_scope(id INTEGER PRIMARY KEY CHECK(id=1),
      cursor INTEGER NOT NULL,scope TEXT NOT NULL);
    INSERT OR IGNORE INTO event_sync_scope VALUES(1,0,'[]');
    CREATE TABLE IF NOT EXISTS event_calendar_bindings(event INTEGER PRIMARY KEY,record TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS event_gmail_bindings(event INTEGER PRIMARY KEY,authorization TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS event_gmail_coverage(event INTEGER PRIMARY KEY,authorization TEXT NOT NULL,cursor INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS event_gmail_catchups(event INTEGER PRIMARY KEY,anchor TEXT NOT NULL,
      authorization TEXT NOT NULL,through INTEGER NOT NULL,evidence TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS event_preparation_sources(event INTEGER PRIMARY KEY,
      authorization TEXT NOT NULL,message TEXT,revision INTEGER NOT NULL)`);
  const zone = cfg.timezone || "UTC";
  const when = ms => {
    const local = moment.tz(ms,zone);
    const offset = local.utcOffset() === 0 ? "UTC" : "UTC" + local.format("Z");
    return local.format("ddd, MMM D [at] h:mm A") + " " + offset;
  };
  const get = id => db.prepare("SELECT * FROM followed_events WHERE id=?").get(id);
  const getIdentity = db.prepare("SELECT * FROM followed_events WHERE organizer=? AND uid=?");
  const calendarRecord = id => db.prepare("SELECT record FROM event_calendar_bindings WHERE event=?").get(id)?.record;
  const gmailRecord = id => db.prepare("SELECT authorization FROM event_gmail_bindings WHERE event=?").get(id)?.authorization;
  const gmailCoverage = db.prepare("SELECT cursor FROM event_gmail_coverage WHERE event=? AND authorization=?");
  const gmailEnrollment = db.prepare(`SELECT min(t.created) AS created FROM personal_event_preparations p
    JOIN personal_event_discovery d USING(request) JOIN personal_event_preparation_mail m USING(request)
    JOIN tasks t USING(request) WHERE p.event=? AND p.invitation LIKE 'https://mail.google.com/mail/u/0/#all/%'`);
  const saveGmailCoverage = db.prepare(`INSERT INTO event_gmail_coverage VALUES(?,?,?)
    ON CONFLICT(event) DO UPDATE SET authorization=excluded.authorization,cursor=CASE
      WHEN authorization=excluded.authorization THEN max(cursor,excluded.cursor) ELSE excluded.cursor END`);
  const gmailCatchup = db.prepare("SELECT authorization,through,evidence FROM event_gmail_catchups WHERE event=? AND anchor=?");
  const saveGmailCatchup = db.prepare("INSERT OR REPLACE INTO event_gmail_catchups VALUES(?,?,?,?,?)");
  const clearGmailCatchup = db.prepare("DELETE FROM event_gmail_catchups WHERE event=?");
  const prepSource = db.prepare(`SELECT p.message AS id,p.revision FROM event_preparation_sources p
    JOIN event_gmail_bindings g ON g.event=p.event AND g.authorization=p.authorization WHERE p.event=?`);
  const savePrepSource = db.prepare("INSERT OR REPLACE INTO event_preparation_sources VALUES(?,?,?,?)");
  function preparationSource(event) {
    const row=prepSource.get(event);
    return !row ? null : row.id ? {id:row.id,revision:row.revision} : {ambiguous:true,revision:row.revision};
  }
  function observePreparationSource(event, authorization, observation) {
    const previous=preparationSource(event);
    const next=mergePreparationSource(previous,observation);
    // Losing access to a grant, seeing only the schedule, or replaying the
    // same message cannot downgrade the last verified preparation revision.
    if (next!==previous) savePrepSource.run(event,authorization,next.id??null,next.revision);
    return next;
  }
  const discovery = () => !!db.prepare("SELECT 1 FROM watches WHERE id='owner:calendar-inbox'").get();
  const followed = db.prepare("SELECT id,organizer FROM followed_events WHERE state='following' ORDER BY organizer,id");
  function mailScope() {
    const rows = followed.all();
    if (discovery()) return [["",rows.map(row => row.id)]];
    const byOrganizer = new Map();
    for (const {id,organizer} of rows) {
      if (!byOrganizer.has(organizer)) byOrganizer.set(organizer,[]);
      byOrganizer.get(organizer).push(id);
    }
    return [...byOrganizer];
  }
  const notes = (id,rev,key,body) => {
    const msg = "event:"+id+":"+key;
    notice(db,msg,"imessage",body);
    db.prepare("INSERT OR IGNORE INTO event_notices VALUES(?,?,?)").run(msg,id,rev);
  };
  const eligible = row => row.state === "following" && !JSON.parse(row.event).ambiguity && !JSON.parse(row.event).cancelled;
  function reschedule(row, now) {
    db.prepare("DELETE FROM event_alerts WHERE event=?").run(row.id);
    const event=JSON.parse(row.event);
    const legacy=cfg.hosted.gmailInvitationWatch;
    if (legacy?.uid===event.uid && legacy.sender?.toLowerCase()===event.organizer && row.state!=="offered") {
      const prior=db.prepare("SELECT id FROM source_reminders WHERE source=? AND slot='day_of'").get(event.uid);
      if (prior) {
        db.prepare("DELETE FROM watches WHERE id=?").run(prior.id);
        db.prepare("DELETE FROM outbox WHERE state='pending' AND id GLOB ?").run("watch:"+prior.id+":*");
      }
    }
    // Retire unsent notifications for obsolete times, including reminders queued before a crash.
    db.prepare(`DELETE FROM outbox WHERE state='pending' AND id IN
      (SELECT outbox FROM event_notices WHERE event=? AND outbox LIKE '%:due:%')`).run(row.id);
    if (!eligible(row)) return;
    const e=JSON.parse(row.event);
    for (const offset of JSON.parse(row.offsets)) {
      const due=e.startMs-offset*minute;
      if (due>=now || ((row.source || calendarRecord(row.id)) && now-due<2*minute))
        db.prepare("INSERT INTO event_alerts VALUES(?,?,?,?)").run(row.id,offset,due,e.rev);
    }
  }
  function update(e, source, now, forwardedOffsets=null, calendarUpdate=null) {
    let row=getIdentity.get(e.organizer,e.uid);
    if (!row && forwardedOffsets===null && (!discovery() || (e.startMs!==null && e.startMs<=now))) return;
    if (!row) {
      const id=Number(db.prepare("INSERT INTO followed_events(organizer,uid,state,event,source,offsets) VALUES(?,?,?,?,?,?)")
        .run(e.organizer,e.uid,e.cancelled?"muted":forwardedOffsets===null?"offered":"following",JSON.stringify(e),source,JSON.stringify(forwardedOffsets??[0])).lastInsertRowid);
      row=get(id);
      if (e.cancelled) return row;
      if (forwardedOffsets===null) {
        notes(id,e.rev,"offer",e.title+" — "+(e.startMs===null?"start needs clarification":when(e.startMs))+". Follow this event and remind you at its start? Reply “Follow #"+id+"” or “Skip #"+id+"”.");
      } else reschedule(row,now);
      return row;
    }
    const old=JSON.parse(row.event);
    if (e.rev<old.rev || (e.rev===old.rev && old.cancelled && !e.cancelled)) return row;
    if (!calendarUpdate && e.rev===old.rev && !e.cancelled && !old.cancelled && old.startMs!==e.startMs) {
      e={...old,ambiguity:"Two copies of this revision give different start times. Which time did the organizer confirm?"};
    }
    if (!calendarUpdate && e.rev===old.rev && old.ambiguity && !e.cancelled) e={...e,ambiguity:old.ambiguity};
    const changed=old.startMs!==e.startMs || old.cancelled!==e.cancelled || old.ambiguity!==e.ambiguity;
    const startFollowing=forwardedOffsets!==null && row.state!=="following";
    const changedOffsets=forwardedOffsets!==null && JSON.stringify(forwardedOffsets)!==row.offsets;
    const offsets=forwardedOffsets??JSON.parse(row.offsets);
    db.prepare("UPDATE followed_events SET event=?,source=COALESCE(?,source),state=?,offsets=? WHERE id=?")
      .run(JSON.stringify(e),source,startFollowing?"following":row.state,JSON.stringify(offsets),row.id);
    row=get(row.id);
    if (row.state==="following" && (changed || startFollowing || changedOffsets)) {
      reschedule(row,now);
      if (changed && (source!==null || calendarUpdate)) {
        const detail=e.ambiguity || (e.cancelled?(calendarUpdate?"Google Calendar shows it was cancelled. I removed its pending reminders.":
          "The organizer cancelled it. I removed its pending reminders."):
          (old.startMs ? "Moved from "+when(old.startMs)+" to " : "Now scheduled for ")+when(e.startMs)+". "+reminderText(row));
        const revision=calendarUpdate?.updated ? e.rev+":"+calendarUpdate.updated : e.rev;
        notes(row.id,e.rev,"change:"+revision+":"+(e.cancelled?"cancel":e.ambiguity?"check":"move"),e.title+". "+detail+(source?"\n"+source:""));
      }
    }
    return row;
  }
  function reminderText(row) {
    const alerts=db.prepare("SELECT due FROM event_alerts WHERE event=? ORDER BY due").all(row.id);
    return alerts.length ? "I’ll remind you "+alerts.map(a=>when(a.due)).join(" and ")+".":"There are no upcoming reminders.";
  }
  function bindReply(row,ackId) {
    if (ackId) db.prepare("INSERT OR IGNORE INTO event_notices VALUES(?,?,?)").run(ackId,row.id,JSON.parse(row.event).rev);
  }
  function queueDue(now, ready) {
    const due=db.prepare(`SELECT a.*,f.source,c.event AS calendar FROM event_alerts a JOIN followed_events f ON a.event=f.id
      LEFT JOIN event_calendar_bindings c ON c.event=f.id WHERE a.due<=?`).all(now);
    for (const a of due) {
      if ((a.source || a.calendar!==null) && !ready.has(a.event)) continue;
      const row=get(a.event),e=JSON.parse(row.event);
      if(eligible(row) && now-e.startMs<minute*2) notes(row.id,e.rev,"due:"+a.due,e.title+(a.offset?" starts "+when(e.startMs)+".":" starts now."));
      db.prepare("DELETE FROM event_alerts WHERE event=? AND offset=?").run(a.event,a.offset);
    }
  }
  function prepareForwarded(text, files, now, ackId) {
    if (!preparationRequest.test(text) || !explicitReminder.test(text)) return null;
    const offsets = leads(text);
    if (!offsets?.length) return null;
    const invitations = files.filter(invitationFile);
    if (invitations.length !== 1) return null;
    const invitation = invitations[0];
    const event = calendar(invitation.bytes);
    if (!event || event.cancelled) return null;
    if (event.startMs !== null && event.startMs <= now &&
        !db.prepare("SELECT 1 FROM followed_events WHERE organizer=? AND uid=?").get(event.organizer,event.uid)) return null;
    event.invitation = invitationName(invitation);
    const row = update(event,null,now,offsets);
    bindReply(row,ackId);
    return {event:row.id,invitation:event.invitation};
  }
  async function readInvitationPages({sender,after,before,signal,authorizationId=null,requireAuthority=false,followed=null}) {
    const visited=new Set(), invitations=[];
    let page=null, authority=authorizationId, reboundFrom=null;
    do {
      signal.throwIfAborted();
      let result;
      try {
        result=await api("/api/integrations/gmail/invitation-mail",{
          mode:followed ? "followed_invitation" : "calendar_changes",sender,discovery:!sender,after,before,page,
          ...(authority && {authorizationId:authority}),
          ...(followed && {uid:followed.uid,...(!page && {includeMessageIds:followed.messages})}),
        },"POST",signal);
      } catch (error) {
        if (page && error.status===409) throw mailAuthorityChanged();
        throw error;
      }
      const current=gmailAuthority(result.authorizationId) ? result.authorizationId : null;
      const rebound=followed && !page && authority && current && current!==authority &&
        result.reboundFromAuthorizationId===authority;
      if ((page || authority) && current!==authority && !rebound || result.reboundFromAuthorizationId && !rebound)
        throw mailAuthorityChanged();
      if (requireAuthority && !current)
        throw Object.assign(Error("Gmail did not verify the invitation account"),{status:502});
      if (rebound) reboundFrom=authority;
      authority=current;
      for (const message of result.messages) {
        if (!message.sender || !gmailMessageId(message.id) || typeof message.calendar!=="string") continue;
        const event=calendar(Buffer.from(message.calendar,"base64url"),message.sender);
        if (event && (!sender || event.organizer===sender) && (!followed || event.uid===followed.uid))
          invitations.push({event,id:message.id,preparationAttachment:message.preparationAttachment});
      }
      page=result.nextPage;
      if (page && visited.has(page)) throw Error("Repeated Gmail page");
      visited.add(page);
    } while (page);
    return {invitations,authorizationId:authority,reboundFrom};
  }
  async function discoverPreparation({text,eventId,identity,authorization,now=Date.now()}) {
    if (!appointmentPreparationIntent(text)) return {candidates:[]};
    const requestedId=eventId || Number(/#(\d+)\b/.exec(text)?.[1] || 0);
    const selected=requestedId ? get(requestedId) : identity && getIdentity.get(identity.organizer,identity.uid);
    if (requestedId && !selected) return {candidates:[]};
    const target=selected || identity;
    if (target && (!address.test(target.organizer) || typeof target.uid!=="string" || !target.uid)) return {candidates:[]};
    const expected=identity?.authorizationId ?? (selected ? gmailRecord(selected.id) : null);
    if (authorization && expected && expected!==authorization)
      throw Object.assign(Error("The Gmail sign-in changed for this appointment."),{status:409,appointmentSelectionChanged:true});
    const {invitations,authorizationId}=await readInvitationPages({sender:target?.organizer || "",
      after:Math.max(1,Math.floor((now-7*day)/1000)),before:Math.floor(now/1000)+1,
      signal:AbortSignal.timeout(10000),authorizationId:authorization ?? expected,requireAuthority:true});
    const grouped=new Map();
    for (const hit of invitations) {
      if (target && (hit.event.organizer!==target.organizer || hit.event.uid!==target.uid)) continue;
      const key=eventKey(hit.event);
      if (!grouped.has(key)) grouped.set(key,[]);
      grouped.get(key).push(hit);
    }
    const entries=[...grouped.values()].map(hits=>{
      hits.sort((a,b)=>b.event.rev-a.event.rev || Number(b.event.cancelled)-Number(a.event.cancelled));
      const newest=hits[0], event={...newest.event};
      if (!event.cancelled && hits.some(hit=>hit.event.rev===event.rev && hit.event.startMs!==event.startMs))
        event.ambiguity="Two copies of this revision give different times. Which time did the organizer confirm?";
      const preparationSource=hits.reduce((previous,hit)=>
        mergePreparationSource(previous,preparationObservation(hit)),null);
      return {candidate:{event,source:gmailLink(newest.id),authorizationId,messageIds:[...new Set(hits.map(hit=>hit.id))],
        preparationSource,checkedThrough:Math.floor(now/1000)},
        titles:[...new Set(hits.map(hit=>hit.event.title).filter(title=>!genericEventTitle.test(title)).map(eventWords))]};
    });
    if (target) return {candidates:entries.map(entry=>entry.candidate)};
    const words=eventWords(text);
    const names=[...new Set(entries.flatMap(entry=>entry.titles))].filter(title=>words.includes(title));
    const exact=new Set(names.filter(name=>!names.some(other=>name!==other && other.includes(name))));
    const descriptor=exact.size ? "" : appointmentDescriptor(text);
    const named=exact.size>0 || !!descriptor;
    const matching=exact.size ? entries.filter(entry=>entry.titles.some(title=>exact.has(title))) : descriptor ?
      entries.filter(entry=>entry.titles.some(title=>title.includes(descriptor))) : entries;
    const active=matching.filter(({candidate:{event}})=>!event.cancelled && (event.startMs===null ? event.ambiguity : event.startMs>now));
    const choices=active.length || !named ? active : matching;
    return {candidates:choices.map(entry=>entry.candidate).sort((a,b)=>
      (a.event.startMs ?? Infinity)-(b.event.startMs ?? Infinity) || a.event.title.localeCompare(b.event.title) ||
      a.event.organizer.localeCompare(b.event.organizer) || a.event.uid.localeCompare(b.event.uid))};
  }
  function prepareInbox(candidate,text,now,ackId) {
    if (!appointmentPreparationIntent(text)) return null;
    const {event,source,authorizationId,messageIds,preparationSource:observation,checkedThrough}=candidate || {};
    if (!event || !address.test(event.organizer) || typeof event.uid!=="string" || !event.uid ||
        !Number.isSafeInteger(event.rev) || event.rev<0 || !Number.isFinite(event.startMs) || event.startMs<=now ||
        event.cancelled || event.ambiguity || !gmailAuthority(authorizationId) ||
        !Array.isArray(messageIds) || !messageIds.length || !messageIds.every(gmailMessageId) ||
        source!==gmailLink(messageIds[0])) return null;
    if (observation != null && (!Number.isSafeInteger(observation.revision) || observation.revision<0 || observation.revision>event.rev ||
        (observation.ambiguous===true ? observation.id!==undefined : !messageIds.includes(observation.id)))) return null;
    const existing=getIdentity.get(event.organizer,event.uid);
    const bound=existing && gmailRecord(existing.id);
    const old=existing && JSON.parse(existing.event);
    if ((bound && bound!==authorizationId) || (old && (old.rev>event.rev ||
        (old.rev===event.rev && (old.cancelled || old.ambiguity || old.startMs!==event.startMs))))) return null;
    const row=update(event,source,now,leads(text));
    db.prepare("INSERT OR IGNORE INTO event_gmail_bindings VALUES(?,?)").run(row.id,authorizationId);
    if (!bound && Number.isSafeInteger(checkedThrough) && checkedThrough>0 && checkedThrough<=Math.floor(now/1000))
      saveGmailCoverage.run(row.id,authorizationId,checkedThrough);
    const verified=observePreparationSource(row.id,authorizationId,observation);
    // The organizer may already be in the last poll's scope. Start a new check
    // before a reminder can use the newly established Gmail account binding.
    checked=0;ready=new Set();next=0;
    bindReply(row,ackId);
    return {event:row.id,invitation:source,preparationSource:verified,
      gmailMessages:verified ? verified.ambiguous ? [] : [verified.id] : messageIds};
  }
  function control(text,files,quoted,now=Date.now(),ackId=null) {
    const offsets=leads(text);
    if (files.length===1 && invitationFile(files[0])) {
      const e=calendar(files[0].bytes);
      if (!e) return null;
      e.invitation=invitationName(files[0]);
      const existing=db.prepare("SELECT * FROM followed_events WHERE organizer=? AND uid=?").get(e.organizer,e.uid);
      if (offsets===null && (!existing || !/^(?:(?:updated|revised|cancelled|canceled) (?:invite|invitation)[.!]?)?$/i.test(text))) return null;
      if (offsets && !offsets.length) return "When should I remind you? For example, send the invitation with “remind me 30 minutes before.”";
      if (!existing && e.startMs!==null && e.startMs<=now) return "That invitation is already past. Please send the current one.";
      const row=update(e,null,now,offsets);
      if (!row) return null;
      bindReply(row,ackId);
      const latest=JSON.parse(row.event);
      return latest.ambiguity || (latest.cancelled?"The organizer cancelled "+latest.title+".":row.state==="following"?"Following "+latest.title+". "+reminderText(row)+
        (row.source || calendarRecord(row.id)?"":" You can forward any revised invitation here."):"This event is not being followed.");
    }
    if (files.length) return null;
    const command=/^(follow|skip|stop following)(?:\s+(?:event\s*)?#(\d+)|\s+(?:this|it)(?: event)?)?[.!]?$/i.exec(text);
    const quotedEvent=quoted && db.prepare("SELECT n.event FROM event_notices n JOIN outbox o ON o.id=n.outbox WHERE o.receipt=?").get(quoted);
    const short=quotedEvent && /^(?:yes(?: please)?|no(?: thanks)?)[.!]?$/i.test(text);
    if (!command && !short) return null;
    const action=command?.[1].toLowerCase() || (/^yes/i.test(text)?"follow":"skip");
    let row=get(Number(command?.[2] || quotedEvent?.event || 0));
    if (!row && !command?.[2] && !quoted) {
      const choices=db.prepare("SELECT * FROM followed_events WHERE state=? LIMIT 2").all(action==="stop following"?"following":"offered");
      if (choices.length===1) row=choices[0];
    }
    if (!row) return "Reply to the event message or include its event number.";
    const state=action==="follow"?"following":"muted", e=JSON.parse(row.event);
    if(row.state!==state) {
      db.prepare("UPDATE followed_events SET state=? WHERE id=?").run(state,row.id);
      row=get(row.id);reschedule(row,now);
    }
    bindReply(row,ackId);
    return state==="muted"?"I’ll stop following "+e.title+".":e.ambiguity || "Following "+e.title+". "+reminderText(row);
  }
  function collectInvitation(hit, newest, preparations) {
    const {event}=hit;
    const key=eventKey(event), prior=newest.get(key);
    const observation=preparationObservation(hit);
    if (observation) preparations.set(key,mergePreparationSource(preparations.get(key),observation));
    if (!prior || prior.event.rev<event.rev || (prior.event.rev===event.rev && event.cancelled))
      newest.set(key,{...hit,event:{...event}});
    else if (prior.event.rev===event.rev && !prior.event.cancelled && prior.event.startMs!==event.startMs)
      prior.event.ambiguity="Two copies of this revision give different times. Which time did the organizer confirm?";
  }
  async function recheckGmailEvent(row, authorization, coveredThrough, after, before, signal) {
    if (!coveredThrough || coveredThrough >= before) return null;
    const anchor=JSON.stringify([authorization,coveredThrough,row.event,row.source]);
    const saved=gmailCatchup.get(row.id,anchor);
    const invite=/^https:\/\/mail\.google\.com\/mail\/u\/0\/#all\/([a-z0-9_-]{1,256})$/i.exec(row.source || "")?.[1];
    const messages=[...new Set([invite,preparationSource(row.id)?.id].filter(id=>gmailMessageId(id) && id.length<=128))];
    const hits=new Map(), sources=new Map(), key=eventKey(row);
    let authority=saved?.authorization;
    if (saved) {
      const evidence=JSON.parse(saved.evidence);
      if (evidence.hit) hits.set(key,evidence.hit);
      if (evidence.source) sources.set(key,evidence.source);
    }
    const begin=Math.max(1,Math.min(after,coveredThrough-gmailOverlap));
    let cursor=saved ? Math.max(begin,Math.min(saved.through,before)-gmailOverlap) : begin;
    let firstWindow=true;
    for (;;) {
      const end=Math.min(before,cursor+gmailWindow+gmailOverlap);
      // Native proves the replacement belongs to the same account before
      // reading any exact invitation window under it.
      let read;
      try {
        read=await readInvitationPages({sender:row.organizer,after:cursor,before:end,signal,
          authorizationId:authorization,requireAuthority:true,followed:{uid:row.uid,messages:firstWindow ? messages : []}});
      } catch (error) {
        if (!firstWindow && error.status===409) throw mailAuthorityChanged();
        throw error;
      }
      if (authority && authority!==read.authorizationId) {
        clearGmailCatchup.run(row.id);
        throw mailAuthorityChanged();
      }
      authority=read.authorizationId;
      firstWindow=false;
      for (const hit of read.invitations) collectInvitation(hit,hits,sources);
      const current=get(row.id);
      if (current?.state!=="following" || current.event!==row.event || current.source!==row.source || gmailRecord(row.id)!==authorization)
        return null;
      saveGmailCatchup.run(row.id,anchor,authority,end,JSON.stringify({hit:hits.get(key),source:sources.get(key)}));
      if (end===before) break;
      cursor=end-gmailOverlap;
    }
    const hit=hits.get(key);
    const old=JSON.parse(row.event);
    const rebound=authority!==authorization;
    if (!hit) return !rebound ? {id:row.id,previous:authorization,authority,rebound,baseline:row.event} : null;
    if (hit.event.ambiguity || hit.event.rev<old.rev || hit.event.rev===old.rev && !hit.event.cancelled &&
        (old.cancelled || old.ambiguity || old.startMs!==hit.event.startMs)) return null;
    return {id:row.id,previous:authorization,authority,rebound,hit,source:sources.get(key),baseline:row.event};
  }
  async function readMail(scope, newCursor) {
    const status=db.prepare(`SELECT e.cursor,s.cursor AS scope_cursor,s.scope
      FROM event_sync e JOIN event_sync_scope s USING(id) WHERE id=1`).get();
    const previous=new Map(JSON.parse(status.scope));
    const priorAuthority=db.prepare("SELECT value FROM meta WHERE id='event-mail-authorization'").get()?.value ?? null;
    const lookback=Math.max(1,newCursor-gmailWindow-gmailOverlap);
    const previouslyCovered=new Set([...previous.values()].flat());
    const signal=AbortSignal.timeout(10000);
    const newest=new Map(), preparations=new Map(), verified=new Set(), rechecks=[];
    let authorizationId=null;
    let recheckScope=false, complete=true, problem;
    const acceptAuthority = authority => {
      if (authorizationId && authority!==authorizationId) throw mailAuthorityChanged();
      authorizationId=authority;
    };
    for(const [sender,events] of scope) {
      const bindings=events.flatMap(id=>{
        const authorization=gmailRecord(id);
        const row=authorization && get(id);
        const durable=row && gmailCoverage.get(id,authorization)?.cursor;
        const legacy=row && authorization===priorAuthority && status.cursor===status.scope_cursor && previouslyCovered.has(id) ? status.cursor : 0;
        // An older journal may have followed a verified invitation just before
        // its first poll. The original preparation request predates that read.
        const enrolled=row && !durable && Math.floor((gmailEnrollment.get(id)?.created || 0)/1000);
        return row ? [{row,authorization,coveredThrough:durable || enrolled || legacy}] : [];
      });
      const covered=new Set(previous.get(sender));
      // An organizer can have more than one event. A newly followed UID
      // needs a catch-up even when we have already been reading that sender.
      const caughtUp=!recheckScope && status.cursor===status.scope_cursor && previous.has(sender) && events.every(id=>covered.has(id));
      const after=caughtUp && status.cursor ? Math.max(1,status.cursor-gmailOverlap) : lookback;
      // Owner-enabled discovery is independent of an existing event's pinned mailbox.
      const pinned=sender && bindings.length
        ? (bindings.find(binding=>binding.authorization===authorizationId) ?? bindings[0]).authorization
        : authorizationId;
      const query={sender,after,before:newCursor+1,signal,authorizationId:pinned};
      let normal, normalAfter=after;
      try {
        let result=await readInvitationPages(query);
        if (result.authorizationId!==priorAuthority) {
          recheckScope=true;
          if (after>lookback) {
            result=await readInvitationPages({...query,after:lookback,authorizationId:result.authorizationId});
            normalAfter=lookback;
          }
        }
        acceptAuthority(result.authorizationId);
        normal=result;
        for (const hit of result.invitations) collectInvitation(hit,newest,preparations);
        for (const id of events) if (!gmailRecord(id)) verified.add(id);
      } catch (error) {
        if (error.mailAuthorityChanged || error.status===409 && pinned && pinned===authorizationId)
          throw mailAuthorityChanged();
        if (!pinned || !bindings.length || ![401,403,409].includes(error.status)) throw error;
        problem=error;
      }
      for (const {row,authorization,coveredThrough} of bindings) {
        if (normal && authorization===normal.authorizationId && coveredThrough>0 &&
            normalAfter<=Math.max(1,coveredThrough-gmailOverlap) && coveredThrough<=newCursor) {
          verified.add(row.id);
          continue;
        }
        try {
          const checked=await recheckGmailEvent(row,authorization,coveredThrough,lookback,newCursor+1,signal);
          if (!checked) { complete=false;continue; }
          acceptAuthority(checked.authority);
          rechecks.push(checked);
        } catch (error) {
          if (error.mailAuthorityChanged || error.status===409 && authorization===authorizationId)
            throw mailAuthorityChanged();
          complete=false;
          problem=error;
        }
      }
      if (!normal && events.some(id=>!gmailRecord(id))) complete=false;
    }
    if (problem && !verified.size && !rechecks.length && !newest.size) throw problem;
    return {newest,preparations,authorizationId,verified,rechecks,complete};
  }
  function applyGmailRecheck(checked, now) {
    const row=get(checked.id);
    if (row?.state!=="following" || gmailRecord(row.id)!==checked.previous ||
        checked.authority!==checked.previous && !checked.rebound) return false;
    if (!checked.hit) return !checked.rebound && row.event===checked.baseline;
    const previous=JSON.parse(row.event), current=checked.hit.event;
    if (eventKey(row)!==eventKey(current) || current.ambiguity || current.rev<previous.rev ||
        current.rev===previous.rev && !current.cancelled &&
          (previous.cancelled || previous.ambiguity || previous.startMs!==current.startMs)) return false;
    const oldSource=preparationSource(row.id);
    if (checked.rebound && !db.prepare("UPDATE event_gmail_bindings SET authorization=? WHERE event=? AND authorization=?")
      .run(checked.authority,row.id,checked.previous).changes) return false;
    if (!checked.rebound) observePreparationSource(row.id,checked.authority,checked.source);
    else if (checked.source && (!oldSource || checked.source.revision>=oldSource.revision)) {
      const source=mergePreparationSource(oldSource,checked.source);
      savePrepSource.run(row.id,checked.authority,source.id??null,source.revision);
    }
    update(current,gmailLink(checked.hit.id),now);
    return true;
  }
  async function readCalendar() {
    const rows=db.prepare(`SELECT f.id,f.uid,f.organizer,b.record FROM followed_events f
      LEFT JOIN event_calendar_bindings b ON b.event=f.id WHERE state='following'
      AND NOT EXISTS(SELECT 1 FROM event_gmail_bindings g WHERE g.event=f.id)
      ORDER BY (SELECT min(due) FROM event_alerts WHERE event=f.id) NULLS LAST,f.id`).all();
    const results=[];
    const signal=AbortSignal.timeout(10000);
    let index=0;
    await Promise.all(Array.from({length:Math.min(rows.length,4)},async()=>{
      while (!signal.aborted && index<rows.length) {
        const row=rows[index++];
        const prior=row.record && JSON.parse(row.record);
        try {
          const match=await api("/api/integrations/google-calendar/followed-event",
            {uid:row.uid,organizer:row.organizer,...(prior && {binding:prior.binding})},"POST",signal);
          if (match?.status==="matched") results.push({row,prior,match});
        } catch {}
      }
    }));
    return results;
  }
  function acceptCalendar({row,prior,match},now,invitation) {
    const current=get(row.id);
    if (current?.state!=="following" || gmailRecord(row.id) || (calendarRecord(row.id)??null)!==row.record) return false;
    const before=JSON.parse(current.event);
    const {event,binding,reboundFromAuthorizationId}=match;
    const previous=prior?.binding;
    if (event?.uid!==before.uid || event.organizer!==before.organizer || typeof event.cancelled!=="boolean" ||
        event.ambiguity || !calendarBinding(binding) || (prior && !calendarBinding(previous))) return false;
    const rebound=reboundFromAuthorizationId!=null;
    if (rebound) {
      // Native has verified the previous binding, same account, and the exact event on the new grant.
      if (reboundFromAuthorizationId!==previous?.authorizationId ||
          binding.authorizationId===previous.authorizationId ||
          (event.cancelled && event.sequence==null)) return false;
    } else if (previous && (previous.id!==binding.id || previous.authorizationId!==binding.authorizationId)) return false;
    const startMs=event.cancelled?null:Date.parse(event.start);
    const rev=event.sequence??(event.cancelled && prior ? before.rev : 0);
    const updated=Date.parse(event.updated) || null;
    if (!Number.isSafeInteger(rev) || rev<before.rev || (!event.cancelled && !Number.isFinite(startMs)) ||
        (prior?.updated && updated && updated<prior.updated)) return false;
    if (event.cancelled && event.sequence==null && !prior) return false;
    if (invitation && (invitation.rev>rev || (invitation.rev===rev && invitation.cancelled))) return false;
    if (rev===before.rev && !event.cancelled) {
      if (before.cancelled) return false;
      const confirmsPrior=prior?.rev===before.rev && prior.startMs===before.startMs && !prior.cancelled;
      if (startMs!==before.startMs && !(confirmsPrior && prior.updated && updated>prior.updated)) return false;
      if (before.ambiguity && !confirmsPrior) return false;
    }
    const item={...before,rev,startMs,cancelled:event.cancelled,ambiguity:"",
      title:typeof event.title==="string" && event.title ? event.title.replace(/[\r\n]/g," ").slice(0,160) : before.title,
      zone:event.timeZone || before.zone};
    const changed=rev!==before.rev || startMs!==before.startMs || item.cancelled!==before.cancelled || !!before.ambiguity;
    if (changed) delete item.invitation;
    const record={binding:{authorizationId:binding.authorizationId,id:binding.id},rev,startMs,cancelled:event.cancelled,updated};
    db.prepare("INSERT OR REPLACE INTO event_calendar_bindings VALUES(?,?)").run(row.id,JSON.stringify(record));
    // Older gateway builds must also treat the event as remote if we roll back.
    db.prepare("UPDATE followed_events SET source='google-calendar' WHERE id=? AND (source IS NULL OR ?)").run(row.id,Number(changed));
    update(item,null,now,null,record);
    return true;
  }
  let activePoll,next=0,checked=0,checkedScope,ready=new Set();
  function poll(now=Date.now(),force=false) {
    if (activePoll) return activePoll;
    if (!force && now<next) return Promise.resolve();
    activePoll=pollScope(now).finally(()=>{activePoll=null;});
    return activePoll;
  }
  async function pollScope(now) {
    const scope=mailScope();
    if (!scope.length) return;
    const serializedScope=JSON.stringify(scope);
    next=now+15000;checked=0;ready=new Set();
    const newCursor=Math.floor(now/1000);
    const [mail,calendar]=await Promise.allSettled([readMail(scope,newCursor),readCalendar()]);
    const fresh=new Set();
    const unchanged=atomic(db,()=>{
      const mailHits=mail.status==="fulfilled" ? mail.value.newest : new Map();
      const authority=mail.status==="fulfilled" ? mail.value.authorizationId : null;
      const calendarVerified=new Set();
      if (calendar.status==="fulfilled") for (const result of calendar.value) {
        const key=eventKey(result.row);
        if (acceptCalendar(result,now,mailHits.get(key)?.event)) {
          fresh.add(result.row.id);
          calendarVerified.add(key);
        }
      }
      if (mail.status==="fulfilled") {
        let complete=mail.value.complete;
        const tracked=new Set(scope.flatMap(([,events])=>events));
        for (const [key,hit] of mailHits) {
          if (calendarVerified.has(key)) continue;
          const existing=getIdentity.get(hit.event.organizer,hit.event.uid);
          const bound=existing && gmailRecord(existing.id);
          if (bound && (bound!==authority || !mail.value.verified.has(existing.id))) continue;
          if (existing?.state==="following" && tracked.has(existing.id) && bound)
            observePreparationSource(existing.id,authority,mail.value.preparations.get(key));
          update(hit.event,gmailLink(hit.id),now);
        }
        for (const checked of mail.value.rechecks) {
          if (applyGmailRecheck(checked,now)) {
            saveGmailCoverage.run(checked.id,checked.authority,newCursor);
            clearGmailCatchup.run(checked.id);
            fresh.add(checked.id);
          } else complete=false;
        }
        if (complete) {
          db.prepare("UPDATE event_sync SET cursor=?,outage=0 WHERE id=1").run(newCursor);
          db.prepare("UPDATE event_sync_scope SET cursor=?,scope=? WHERE id=1").run(newCursor,serializedScope);
          db.prepare("INSERT OR REPLACE INTO meta VALUES('event-mail-authorization',?)").run(authority);
        } else db.prepare("UPDATE event_sync SET outage=1 WHERE id=1").run();
      } else {
        db.prepare("UPDATE event_sync SET outage=? WHERE id=1").run([401,403,409].includes(mail.reason?.status) ? 1 : 2);
      }
      if (JSON.stringify(mailScope())!==serializedScope) return false;
      if (mail.status==="fulfilled") for (const id of scope.flatMap(([,events])=>events)) {
        if (!mail.value.verified.has(id)) continue;
        const gmail=gmailRecord(id);
        if (gmail) {
          if (gmail===authority) {
            saveGmailCoverage.run(id,gmail,newCursor);
            clearGmailCatchup.run(id);
            fresh.add(id);
          }
          continue;
        }
        const bound=calendarRecord(id);
        if (!bound) { fresh.add(id);continue; }
        const row=get(id);
        const hit=mailHits.get(eventKey(row))?.event;
        if (hit && hit.rev>JSON.parse(bound).rev && hit.rev===JSON.parse(row.event).rev && !hit.ambiguity)
          fresh.add(id);
      }
      queueDue(now,fresh);
      return true;
    });
    checked=unchanged?Date.now():0;
    checkedScope=serializedScope;
    ready=fresh;
    if (!unchanged) next=now;
    else if (mail.status==="rejected" && !fresh.size) next=now+30000;
  }
  function readyReminderEvents() {
    return !activePoll && checked>0 && Date.now()-checked<30000 && checkedScope===JSON.stringify(mailScope()) ? [...ready] : [];
  }
  async function refreshPreparationTime(event) {
    const calendarBound=!!calendarRecord(event);
    if (!gmailRecord(event) && !calendarBound) return true;
    // An earlier poll may already have read Calendar while it waits on another provider.
    if (calendarBound && activePoll) await activePoll;
    await poll(Date.now(),true);
    return readyReminderEvents().includes(event);
  }
  return {poll,control,prepareForwarded,discoverPreparation,prepareInbox,preparationSource,refreshPreparationTime,readyReminderEvents,canDeliverReminders:()=>readyReminderEvents().length>0,
    health:()=>db.prepare("SELECT outage FROM event_sync WHERE id=1").get().outage};
}

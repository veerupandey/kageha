const preparation = [
  /^what (?:(?:should|do|must|can|will) )?(?:i|we) (?:(?:need|have) to )?(?:bring|prepare|take)$/i,
  /^how (?:should|do) (?:i|we) prepare$/i,
  /^(?:(?:what(?:'s| is)|show me|send me) )?(?:the )?(?:new|updated|latest|current|revised) (?:prep(?:aration)? )?(?:checklist|instructions|packing list)$/i,
  /^(?:(?:which|what) entrance(?: (?:should|do) (?:i|we) use)?|the entrance)$/i,
];
const timing = [
  /^(?:when|what time) (?:does|did|will|is|was) (?:it|(?:the|my|our|that) (?:appointment|meeting|consultation|interview|event|visit)) (?:start|begin|move to|moved to|scheduled for)$/i,
  /^(?:what(?:'s| is)|check|tell me) (?:the |my |our )?(?:new|current|revised|updated) (?:appointment )?time$/i,
  /^when is (?:the|my|our|that) (?:appointment|meeting|consultation|interview|event|visit)$/i,
];
const clock = /^what time is it$/i;
const generic = /^(?:(?:my|our|the|this|that)\s+)?(?:appointment|meeting|consultation|interview|event|visit)$/i;
const namedTiming = /^(?:when is|what time is)\s+([^.!?,:\n]{2,100}\s+(?:appointment|meeting|consultation|interview|event|visit))$/i;
const normalize = text => text.normalize("NFKC").toLowerCase().match(/[\p{L}\p{N}]+/gu)?.join(" ") || "";

const noteTimeQuestion = /^(?:(?:quick )?check(?: for (?:my|our) calendar)?[.!]\s*)?(?:what time|when) (?:is|was|did|do|should)\b[^?]{0,160}\b(?:appointment|consultation|interview|meeting|visit)\b[^?]*\?(?:\s+(?:we already discussed this|(?:use|check) (?:the|my|our) (?:saved |private )?(?:appointment )?note(?: we saved)?)[.!]?)?$/i;

export function asksForRememberedAppointmentTime(text) {
  return typeof text === "string" && text.length <= 300 && noteTimeQuestion.test(text.trim());
}

function clockTimes(text) {
  const times = new Map();
  for (const match of text.matchAll(/\b(?:(0?[1-9]|1[0-2])(?::([0-5]\d))?\s*([ap])\.?m\b\.?|([01]?\d|2[0-3]):([0-5]\d)\b)/gi)) {
    const [, hour, minutes = "00", meridiem, militaryHour, militaryMinute] = match;
    const value = hour ? (Number(hour) % 12 + (meridiem.toLowerCase() === "p" ? 12 : 0)) * 60 + Number(minutes)
      : Number(militaryHour) * 60 + Number(militaryMinute);
    times.set(value, hour ? `${Number(hour)}:${minutes} ${meridiem.toLowerCase()}.m.` : `${militaryHour}:${militaryMinute}`);
  }
  return times;
}

// A private note proves what was saved. Only promote its time, never an action claim from the model's prose.
export function rememberedAppointmentTime(events, turn, request, answer) {
  if (!asksForRememberedAppointmentTime(request) || typeof answer !== "string" || answer.length > 4000 ||
      /\b(?:booked|confirmed|cancelled|canceled|reserved|paid)\b|\b(?:i|we)\s+(?:moved|changed|updated|rescheduled)\b/i.test(answer)) return null;
  const answerTimes = clockTimes(answer);
  if (answerTimes.size !== 1) return null;
  const times = new Map();
  for (const event of events) {
    const card = event.tool_card;
    if (event.turn_id !== turn || event.kind !== "tool_card" || card?.status !== "done" || card.cached ||
        !["memory_get", "memory_search"].includes(card.name) || typeof card.result_preview !== "string" ||
        card.result_preview.length > 32768) continue;
    try {
      const {value} = JSON.parse(card.result_preview);
      for (const note of Array.isArray(value) ? value : [value]) {
        if (note?.tombstone !== false || note.kind !== "note" || typeof note.body !== "string" ||
            !/\b(?:appointment|consultation|interview|meeting|visit)\b/i.test(note.body) ||
            /\b(?:cancelled|canceled|not confirmed|tentative)\b/i.test(note.body)) continue;
        const noteTimes = clockTimes(note.body);
        if (noteTimes.size === 1) for (const [time, label] of noteTimes) times.set(time, label);
      }
    } catch {
      // A partial or invalid native receipt cannot attest the saved time.
    }
  }
  if (times.size !== 1) return null;
  const [time, label] = times.entries().next().value;
  return answerTimes.has(time) ? label : null;
}

export function appointmentFollowupIntent(text) {
  let action = text.trim().replace(/’/g,"'").replace(/[.!?]+$/,"");
  let scope;
  const revisit = /\s+(?:now|again)$/i;
  const namedReturn = /^(?:back to|returning to|for|about)\s+([^.!?,:\n]{2,100})[.!?,:]\s+(.+)$/i.exec(action);
  const namedTail = !namedReturn && /^(.*?)\s+for\s+([^.!?,:\n]{2,100})$/i.exec(action);
  if (namedReturn) [,scope,action] = namedReturn;
  else if (namedTail && !timing.some(pattern=>pattern.test(action.replace(revisit,"")))) [,action,scope] = namedTail;
  const returning = revisit.test(action) || !!scope && revisit.test(scope);
  scope = scope?.trim().replace(revisit,"");
  action = action.trim().replace(revisit,"").replace(/^(?:and|so|please)[, ]+/i,"").replace(/\s+/g," ");
  if (preparation.some(pattern=>pattern.test(action)))
    return {kind:"prep",scope,fallback:returning || !!scope || /\b(?:new|updated|latest|current|revised)\b/i.test(action)};
  if (timing.some(pattern=>pattern.test(action)) || returning && /^what time$/i.test(action))
    return {kind:"time",scope,fallback:!!scope || /\bappointment\b/i.test(action)};
  if (clock.test(action)) return {kind:"time",scope,onlyExplicit:true};
  const subject = !scope && namedTiming.exec(action)?.[1];
  if (subject) return {kind:"time",scope:subject,fallback:true};
  return null;
}

export function savedAppointmentFollowup(db, channel, intent, {quoted = false, event, work} = {}) {
  if (!intent || channel !== "imessage" || quoted && !event || intent.onlyExplicit && !quoted && !intent.scope ||
      !db.prepare("SELECT 1 FROM sqlite_master WHERE name='followed_events' AND type='table'").get()) return null;
  const rows = db.prepare(`SELECT p.event,p.invitation,t.id AS task,t.session,r.work,
    f.state,json_extract(f.event,'$.title') AS label,json_extract(f.event,'$.startMs') AS start,
    json_extract(f.event,'$.cancelled') AS cancelled
    FROM personal_event_preparations p JOIN tasks t ON t.request=p.request
    JOIN followed_events f ON f.id=p.event
    LEFT JOIN personal_work_runs r ON r.task=t.id LEFT JOIN personal_work w ON w.id=r.work
    WHERE t.channel=? AND t.state<>'cancelled' AND (r.task IS NULL OR r.revision=w.revision)
    ORDER BY (t.session IS NOT NULL) DESC,t.id DESC`).all(channel);
  const focus = work || db.prepare("SELECT work FROM personal_topic_focus WHERE channel=?").get(channel)?.work;
  let candidates;
  if (event) {
    candidates = rows.filter(row=>row.event===event && (!work || row.work===work));
  } else if (intent.scope && !generic.test(intent.scope)) {
    const scope = normalize(intent.scope.replace(/^(?:my|our|the)\s+/i, ""));
    const name = row => normalize(row.label || "");
    const exact = rows.filter(row=>name(row)===scope);
    const alias = scope.replace(/\s+(?:appointment|meeting|consultation|visit|interview|event)$/i, "");
    if (!scope) return null;
    candidates = exact.length ? exact : rows.filter(row=>alias.length>=3 && (" "+name(row)+" ").includes(" "+alias+" "));
  } else {
    const inFocus = focus && rows.filter(row=>row.work===focus);
    if (inFocus?.length) candidates = inFocus;
    else if (intent.fallback) candidates = rows.filter(row=>row.state==="following" && row.start>=Date.now() && !row.cancelled);
    else return null;
  }
  const byEvent = new Map();
  for (const candidate of candidates) {
    if (!byEvent.has(candidate.event) || focus && candidate.work === focus && byEvent.get(candidate.event).work !== focus)
      byEvent.set(candidate.event,candidate);
  }
  const options = [...byEvent.values()];
  if (options.length === 1) return {target:options[0]};
  if (options.length > 1) return {options};
  return null;
}

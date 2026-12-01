import { bookingScript } from "./booking-terms.mjs";

const venueLabel = /^(?:restaurant(?: name)?|venue|location|provider|business)\s*:\s*(.+)$/;
const bookingObject = "(?:reservation|booking|appointment)";
const pendingBooking = new RegExp(`(?:your|this|the submitted|the requested|the) ${bookingObject}(?: request)?`,"i");
const refused = new RegExp(`\\b(?:(?:could not|couldn't|cannot|can't|was unable to|were unable to) (?:book|accept|confirm|honou?r|reschedule|move|change) (?:${pendingBooking.source}|(?:the|your|this) request)|(?:declined|rejected) ${pendingBooking.source}|${pendingBooking.source} (?:was |has been |is )?(?:declined|rejected|not accepted))\\b`,"i");
const cancelled = new RegExp(`\\b(?:${bookingObject}[^.!?\\n]{0,150}?(?:(?:has been|was|is) )?(?:cancelled|canceled)|(?:cancelled|canceled) (?:your|the|this) ${bookingObject})\\b`,"i");
const reference = /\b(?:original\s+)?(?:reservation|booking|appointment|confirmation)\s*(?:(?:code|number|reference|id)\b\s*[:#]?|#)\s*([a-z0-9][a-z0-9_-]{2,63})\b/gi;
const bareReference = /\b(?:reference|venue code)\s*[:#]?\s*([a-z0-9][a-z0-9_-]{2,63})\b/gi;
const withdrawnWords = /\b(?:not|never|hasn't|wasn't|isn't|couldn't|can't|pending|in progress|scheduled to|will be|may be|might be|can be|conditional|requested only)\b|[?]/i;
const uncertainRefusal = /\b(?:if|maybe|perhaps|might|may not|not yet|pending|in progress|still checking|will contact)\b|[?]/i;
const sampleOutcome = /\b(?:sample|example|draft|demo|test|template|preview|previous|old) (?:booking|reservation|appointment|confirmation|cancellation|status)\b/i;

const clean = value => typeof value === "string"
  ? value.normalize("NFKC").toLowerCase().replace(/[’‘]/g,"'").replace(/[^\S\r\n]+/g," ").trim() : "";
const escape = value => value.replace(/[.*+?^${}()|[\]\\]/g,"\\$&");
const lines = value => value.split(/\r?\n|\s*[|·•]\s*|\s+—\s+/).map(line=>line.trim()).filter(Boolean);
const sentences = value => value.split(/\r?\n|(?<=[.!?])\s+/).map(line=>line.trim()).filter(Boolean);
const trimVenue = value => value.trim().replace(/[.!]+$/,"");
const labels = value => lines(value).flatMap(line=>venueLabel.exec(line)?.[1] ?? []).map(trimVenue);
const references = value => [...new Set([...value.matchAll(reference),...value.matchAll(bareReference)]
  .map(match=>match[1]).filter(code=>/[0-9_-]/.test(code)))];

function bookedVenue(record, submission) {
  const named = labels(submission);
  if (named.length) return new Set(named).size===1 ? named[0] : null;
  const fromSubmission = /^([\p{L}][\p{L}\p{N} &'’.-]{1,75}?)\s+(?:reservation|booking|appointment)\s+(?:for|on|at|with)\b/iu.exec(submission)?.[1] ||
    /\b(?:reservation|booking|appointment)\s+(?:[^.!?\n]{0,55}?\s+)?at\s+([\p{L}][\p{L}\p{N} &'’.-]{1,75}?)(?=\s+(?:on|for|at)\s|[!,;]|$)/iu.exec(submission)?.[1];
  return trimVenue(fromSubmission || clean(bookingScript(record.kind,record.request)?.business));
}

function evidenceNamesVenue(quote, evidence, venue, outcome) {
  if (!venue || labels(evidence).some(label=>label!==venue)) return false;
  if (labels(quote).includes(venue) || lines(quote).some(line=>trimVenue(line)===venue)) return true;
  const subject = new RegExp(`^${escape(venue)}(?=[.!,]|\\s)`,"i");
  const location = new RegExp(`\\b(?:at|with|from) ${escape(venue)}(?=$|[.!?,;:]|\\s+(?:on|at|for|was|is|has|could|cannot|declined|cancelled|canceled)\\b)`,"i");
  return sentences(quote).some(statement=>outcome.test(statement) &&
    (subject.test(statement) || location.test(statement)));
}

export function matchesBookingOutcome({op,record,submission,quote,evidence,matchesDetails}) {
  if (!record || typeof submission!=="string" || !submission || typeof quote!=="string" || !quote ||
      typeof evidence!=="string" || !evidence.includes(quote)) return false;
  const raw=clean(quote), full=clean(evidence), expected=clean(submission);
  if (sampleOutcome.test(full)) return false;
  if (op==="unavailable") {
    return ["book","reschedule"].includes(record.submission_kind) && !uncertainRefusal.test(raw) && refused.test(raw) &&
      evidenceNamesVenue(raw,full,bookedVenue(record,expected),refused) &&
      typeof matchesDetails==="function" && matchesDetails(submission,quote);
  }
  if (op!=="cancelled" || record.submission_kind!=="cancel" || !record.confirmation ||
      withdrawnWords.test(raw) || !cancelled.test(raw)) return false;
  const original=clean(record.confirmation);
  const confirmed=references(original), seen=references(full);
  const venue=bookedVenue(record,expected) || bookedVenue(record,original);
  if (!evidenceNamesVenue(raw,full,venue,cancelled) || confirmed.length>1) return false;
  if (confirmed.length===1) {
    const [originalRef]=confirmed;
    const exact=new RegExp(`(?<![a-z0-9_-])${escape(originalRef)}(?![a-z0-9_-])`,"i");
    return seen.every(value=>value===originalRef) && (sentences(raw).some(statement=>cancelled.test(statement)&&exact.test(statement)) ||
      references(raw).includes(originalRef));
  }
  return typeof matchesDetails==="function" && matchesDetails(record.confirmation,quote);
}

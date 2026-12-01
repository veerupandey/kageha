import { checkoutUrl } from "./booking-checkout.mjs";
import { matchesApprovedCheckout } from "./booking-terms.mjs";

const reservationReference = /^[a-z0-9_-]{3,128}$/i;
const mailId = /^[a-z0-9_-]{1,128}$/i;
const authority = /^[a-z0-9_:-]{1,128}$/i;
const dateFormat = new Intl.DateTimeFormat("en-US",{
  timeZone:"UTC",weekday:"short",month:"short",day:"numeric",
});
const bookingDate = /^(\d{4})-(\d\d)-(\d\d)$/;
const mailDate = /^([a-z]{3}), ([a-z]{3}) (\d{1,2})$/i;
const localClock = /^(\d{1,2}):([0-5]\d) ([ap]m)$/i;

function minutes(clock) {
  const match = typeof clock === "string" && localClock.exec(clock);
  if (!match) return null;
  const [,hour,minute,period] = match;
  if (Number(hour)<1 || Number(hour)>12) return null;
  return Number(hour)%12*60+Number(minute)+(period.toLowerCase()==="pm" ? 720 : 0);
}

function checkoutFacts(form) {
  if (typeof form?.url !== "string" ||
      checkoutUrl("browser_click on " + form.url + " using observed control Complete reservation")!==form.url)
    return null;
  const url = new URL(form.url);
  const day = url.searchParams.get("date");
  if (!bookingDate.test(day)) return null;
  const instant = new Date(day+"T12:00:00Z");
  if (!Number.isFinite(instant.getTime()) || instant.toISOString().slice(0,10)!==day) return null;
  const time = /^([01]\d|2[0-3]):([0-5]\d)$/.exec(url.searchParams.get("time"));
  const clock = minutes(form.clock);
  const people = url.searchParams.get("people");
  if (!time || clock!==Number(time[1])*60+Number(time[2]) || !/^[1-9]\d?$/.test(people) ||
      ![people,Number(people)].includes(form.guests) || typeof form.vendor!=="string" ||
      form.vendor.toLowerCase()!==url.pathname.split("/").at(-1).replaceAll("-"," ")) return null;
  return {day,displayDay:dateFormat.format(instant).toLowerCase(),clock,guests:Number(people)};
}

function exactLocalDay(value, expected) {
  const match = typeof value === "string" && mailDate.exec(value);
  return !!match && `${match[1]}, ${match[2]} ${Number(match[3])}`.toLowerCase()===expected;
}

function sameMail(a,b) {
  return ["received","vendor","reference","status","date","clock","guests"].every(key=>a[key]===b[key]);
}

export function matchBookingReceiptMail({form,reference,after,now,reply} = {}) {
  if (reply?.complete!==true || typeof reply.authorizationId!=="string" || !authority.test(reply.authorizationId) ||
      !Array.isArray(reply.messages) || typeof reference!=="string" || !reservationReference.test(reference) ||
      !Number.isSafeInteger(after) || after<=0 || !Number.isSafeInteger(now) || now<=after ||
      !Number.isSafeInteger((now+1)*1000)) return null;
  const facts = checkoutFacts(form);
  if (!facts) return null;

  const expected = reference.toLowerCase();
  const seen = new Map();
  const candidates = [];
  for (const message of reply.messages) {
    const relevant = typeof message?.reference==="string" && message.reference.toLowerCase()===expected;
    const validId = typeof message?.id==="string" && mailId.test(message.id);
    if (validId) {
      const previous = seen.get(message.id);
      if (previous && (relevant || previous.relevant) && !sameMail(previous.message,message)) return null;
      if (previous) continue;
      seen.set(message.id,{message,relevant});
    }
    if (!relevant) continue;
    if (!validId || !Number.isSafeInteger(message.received) ||
        message.received<=0 || message.received>=(now+1)*1000) return null;
    // The saved dispatch timestamp has second precision. A receipt in that
    // same second cannot establish that it arrived after dispatch.
    if (message.received<(after+1)*1000) continue;
    if (message.reference!==reference) return null;
    candidates.push(message);
  }
  const [latest,other] = candidates.sort((a,b)=>b.received-a.received);
  if (!latest || other?.received===latest.received || latest.status!=="confirmed" ||
      typeof latest.vendor!=="string" || latest.vendor.toLowerCase()!==form.vendor.toLowerCase() ||
      !exactLocalDay(latest.date,facts.displayDay) || minutes(latest.clock)!==facts.clock ||
      latest.guests!==facts.guests) return null;

  const quote = `Venue: ${latest.vendor}\nReservation confirmed.\nDate: ${facts.day}\nTime: ${form.clock}\nParty size: ${facts.guests}\nConfirmation #${reference}.`;
  if (!matchesApprovedCheckout(form,quote)) return null;
  return {id:latest.id,received:latest.received,authorizationId:reply.authorizationId,reference,quote};
}

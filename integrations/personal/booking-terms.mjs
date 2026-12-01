// A small, checkable fast path for a fully specified owner request. More open-ended
// requests use the usual proposal/approval flow. The model cannot supply the script.
const day =
  "(?:Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday|\\d{4}-\\d{2}-\\d{2})";
const time = "(?:1[0-2]|0?[1-9])(?::[0-5]\\d)? ?(?:am|pm)";
const clocks = /\b(1[0-2]|0?[1-9])(?::([0-5]\d))?\s*([ap])\.?m\.?\b|\b([01]?\d|2[0-3]):([0-5]\d)\b/gi;

function bookingClocks(text) {
  return Array.from(text.matchAll(clocks), ([, h, m, period, hour, minutes]) => {
    const face = hour ? Number(hour) : Number(h) % 12;
    return {
      minute: face % 12 * 60 + Number(m || minutes || 0),
      period: period?.toLowerCase() || (face === 0 || face > 12 ? face >= 12 ? "p" : "a" : null),
    };
  });
}

export function matchesBookingTime(expected, evidence) {
  const wanted = bookingClocks(expected);
  const seen = bookingClocks(evidence);
  return !wanted.length || (seen.length > 0 && seen.every(actual =>
    wanted.some(slot => slot.minute === actual.minute && (!slot.period || slot.period === actual.period))));
}

const sizes = ["one","two","three","four","five","six","seven","eight","nine","ten","eleven","twelve"];
const partySize = new RegExp("\\b(?:\\d{1,2}|" + sizes.join("|") +
  ") (?=guests?\\b|people\\b)|\\b(?:party of|table for|confirmed for|reserved for) (\\d{1,2}|" + sizes.join("|") + ")\\b","i");
const calendarDate = /\b(?:\d{4}-\d{2}-\d{2}|(?:Jan(?:uary)?|Feb(?:ruary)?|Mar(?:ch)?|Apr(?:il)?|May|Jun(?:e)?|Jul(?:y)?|Aug(?:ust)?|Sep(?:t(?:ember)?)?|Oct(?:ober)?|Nov(?:ember)?|Dec(?:ember)?)\.? \d{1,2},? \d{4})\b/i;

export function matchesBookingDetails(expected, evidence) {
  if (!matchesBookingTime(expected,evidence)) return false;
  const party = text => {
    const match = partySize.exec(text);
    const value = match?.[1] || match?.[0].trim();
    return value ? Number(value) || sizes.indexOf(value.toLowerCase()) + 1 : null;
  };
  const wantedParty = party(expected);
  const actualParty = party(evidence);
  const wantedDate = calendarDate.exec(expected)?.[0];
  const actualDate = calendarDate.exec(evidence)?.[0];
  const utcDate = value => Date.parse(/^\d{4}-/.test(value) ? value : value + " UTC");
  return (!wantedParty || !actualParty || wantedParty === actualParty) &&
    (!wantedDate || !actualDate || utcDate(wantedDate) === utcDate(actualDate));
}

const receiptMonths = ["january","february","march","april","may","june","july","august","september","october","november","december"];
const monthNames = receiptMonths.map(month=>month === "may" ? month : month === "september" ? "sep(?:t(?:ember)?)?"
  : month.slice(0,3) + "(?:" + month.slice(3) + ")?").join("|");
const receiptDates = new RegExp("\\b(?:(\\d{4})-(\\d{2})-(\\d{2})\\b|(" + monthNames + ")\\.?\\s+(\\d{1,2})(?:,?\\s+(\\d{4}))?\\b|(\\d{1,2})\\s+(" + monthNames + ")\\.?\\s+(\\d{4})\\b)","gi");
const receiptClocks = /\b(\d{1,2})(?::(\d{2}))?\s*([ap])\.?\s*m\.?\b|\b(\d{1,2}):(\d{2})\b/gi;
const guestNumber = "(?:\\d{1,2}|" + sizes.join("|") + ")";
const guestCount = "(" + guestNumber + ")";
const receiptGuests = new RegExp("\\b(?:(?:party(?: size)?|guests?|people)\\s*:\\s*" + guestCount +
  "|(?:party of|table for|confirmed for|booked for|reserved for)\\s+" + guestCount +
  "(?:\\s+(?:guests?|people))?|" + guestCount + "\\s+(?:guests?|people))\\b","gi");
const guestRange = guestNumber + "\\s*(?:[/–—-]|\\bto\\b|\\band\\b|&)\\s*" + guestNumber;
const uncertainGuests = new RegExp("\\b(?:(?:party(?: size| of)?|table for|guests?)\\s*:?\\s*" + guestRange +
  "|" + guestRange + "\\s+(?:guests?|people))\\b","i");
const normalizeReceipt = text=>text.normalize("NFKC").toLowerCase().replace(/[’‘]/g,"'").replace(/[^\S\r\n]+/g," ").trim();
const definiteReceipt = /^\s*(?:status\s*:\s*)?(?:confirmed|booked|reserved)[.!]?\s*$/m;
const definiteBooking = /\b(?:reservation|booking|table)(?:\s+at\s+[^|·•,;!?\n]{1,100}?)?\s+(?:(?:is|was|has been)\s+)?(?:confirmed|booked|reserved)\b|\b(?:confirmed|booked|reserved)\s+(?:your|a|the)\s+(?:reservation|booking|table)\b/;

function receiptDate(match) {
  const [,isoYear,isoMonth,isoDay,name,day,year,dayFirst,firstMonth,firstYear] = match;
  const y = Number(isoYear || year || firstYear);
  const m = isoMonth ? Number(isoMonth) - 1 : receiptMonths.findIndex(month=>month.startsWith((name || firstMonth).slice(0,3)));
  const d = Number(isoDay || day || dayFirst);
  const date = new Date(Date.UTC(y,m,d));
  return date.getUTCFullYear() === y && date.getUTCMonth() === m && date.getUTCDate() === d ? date.getTime() : null;
}

function receiptClock([,spokenHour,spokenMinute,period,plainHour,plainMinute]) {
  const hour = Number(spokenHour || plainHour);
  const minute = Number(spokenMinute || plainMinute || 0);
  if (minute > 59 || (period ? hour < 1 || hour > 12 : hour > 23 || (hour >= 1 && hour <= 12))) return null;
  return (period ? hour % 12 + (period === "p" ? 12 : 0) : hour) * 60 + minute;
}

const weekdays = ["sunday","monday","tuesday","wednesday","thursday","friday","saturday"];
const weekdayNames = new RegExp("\\b(" + weekdays.join("|") + ")\\b","g");

function submittedDates(text) {
  const normalized = normalizeReceipt(text);
  return {
    dates:[...normalized.matchAll(receiptDates)].map(receiptDate),
    weekdays:[...normalized.matchAll(weekdayNames)].map(([,day])=>weekdays.indexOf(day)),
  };
}

function submittedGuests(text) {
  const counts = [...text.matchAll(receiptGuests)].flatMap(match => {
    const remainder = text.slice(match.index+match[0].length);
    if (/^(?::\d|\s*[ap]\.?m\.?\b)/i.test(remainder)) return [];
    const value = match[1] || match[2] || match[3];
    return [Number(value) || sizes.indexOf(value.toLowerCase()) + 1];
  });
  return new Set(counts);
}

export function bookingEvidenceNamesVendor(evidence, business) {
  if (typeof evidence !== "string" || typeof business !== "string") return false;
  const name = normalizeReceipt(business);
  return !!name && receiptVenues(normalizeReceipt(evidence),name);
}

export function matchesSubmittedBooking(expected, evidence, {change = ""} = {}) {
  const proposedClocks = bookingClocks(change);
  const wantedClocks = proposedClocks.length ? proposedClocks : bookingClocks(expected);
  const seenClocks = bookingClocks(evidence);
  if (wantedClocks.length) {
    const slot = wantedClocks[0];
    if (!wantedClocks.every(time=>time.minute===slot.minute && time.period===slot.period) ||
        !seenClocks.length || !seenClocks.every(time=>time.minute===slot.minute && (!slot.period || time.period===slot.period)))
      return false;
  }
  const changed = submittedDates(change);
  const wanted = changed.dates.length || changed.weekdays.length ? changed : submittedDates(expected);
  const seen = submittedDates(evidence);
  if (wanted.dates.length || wanted.weekdays.length) {
    const date = wanted.dates[0];
    if (wanted.dates.length && (date == null || !wanted.dates.every(value=>value===date) ||
        !seen.dates.length || !seen.dates.every(value=>value===date))) return false;
    const day = date == null ? wanted.weekdays[0] : new Date(date).getUTCDay();
    const seenDays = [...seen.weekdays,...seen.dates.map(value=>value == null ? null : new Date(value).getUTCDay())];
    if (!wanted.weekdays.every(value=>value===day) || !seenDays.length || !seenDays.every(value=>value===day)) return false;
  }
  const changedGuests = submittedGuests(change);
  const expectedGuests = changedGuests.size ? changedGuests : submittedGuests(expected);
  if (!expectedGuests.size) return true;
  const seenGuests = submittedGuests(evidence);
  return !uncertainGuests.test(expected) && !uncertainGuests.test(evidence) &&
    expectedGuests.size===1 && seenGuests.size===1 && seenGuests.has(expectedGuests.values().next().value);
}

function oneReceiptValue(text, pattern, parse) {
  const matches = [...text.matchAll(pattern)];
  return matches.length === 1 ? parse(matches[0]) : null;
}

function receiptVenues(text, expected) {
  const ending = "(?=\\s+(?:on|at|for|is|was|has been)\\b|[.,;!?]|$)";
  const afterStatus = new RegExp("\\b(?:reservation|booking|table)\\s+(?:(?:is|was|has been)\\s+)?(?:confirmed|booked|reserved)(?:\\s+for\\s+(?:\\d{1,2}|[a-z]+)(?:\\s+(?:guests?|people))?)?\\s+at\\s+(.+?)" + ending,"g");
  const beforeStatus = new RegExp("\\b(?:reservation|booking|table)\\s+at\\s+(.+?)" + ending,"g");
  const venues = [];
  for (const block of text.split(/\r?\n|\s*[|·•]\s*|\s+—\s+|[,\s]+(?=(?:restaurant(?: name)?|venue|location|date|time|party size|guests)\s*:)/)) {
    const line = block.trim().replace(/[.!]+$/, "");
    const labeled = /^(?:restaurant(?: name)?|venue|location)\s*:\s*(.+)$/.exec(line);
    const branded = /^(.+?)\s+(?:(?:reservation|booking)\s+(?:(?:is|was|has been)\s+)?(?:confirmed|booked|reserved)\b|(?:confirmed|booked|reserved)\s+(?:your|a|the)\s+(?:reservation|booking|table)\b)/.exec(line);
    for (const [,name] of [...line.matchAll(afterStatus),...line.matchAll(beforeStatus)]) venues.push(name);
    if (labeled) venues.push(labeled[1]);
    else if (branded && !/^(?:your|my|the|a)$/.test(branded[1])) venues.push(branded[1]);
    else if (line === expected) venues.push(line);
  }
  return venues.length > 0 && venues.every(venue=>venue.trim().replace(/[.!]+$/, "") === expected);
}

export function matchesApprovedCheckout(form, quote) {
  if (typeof quote !== "string" || quote.length > 1800 || typeof form?.vendor !== "string" ||
      !form.vendor.trim() || !Array.isArray(form.dates) || typeof form.clock !== "string") return false;
  const text = normalizeReceipt(quote);
  if (/\?|\b(?:not|never|isn't|wasn't|hasn't|haven't|won't|pending|unconfirmed|tentative|awaiting|cancelled|canceled|declined|unavailable|alternative|instead|couldn't|cannot|failed|sold out|if|or|utc|gmt|pst|pdt|mst|mdt|cst|cdt|est|edt)\b|\b(?:no|previous|old|sample|example|draft) (?:booking|reservation|confirmation)\b/.test(text)) return false;
  if (/\b(?:will be|should be|can be|to be|needs to be)\s+(?:confirmed|booked|reserved)\b|\b\d{1,4}\/\d{1,2}\b/.test(text) || uncertainGuests.test(text)) return false;
  if (!definiteReceipt.test(text) && !definiteBooking.test(text)) return false;
  const vendor = normalizeReceipt(form.vendor);
  if (!receiptVenues(text,vendor)) return false;
  const date = oneReceiptValue(text,receiptDates,receiptDate);
  const clock = oneReceiptValue(text,receiptClocks,receiptClock);
  const guests = oneReceiptValue(text,receiptGuests,([,label,phrase,trailing])=>{
    const value = label || phrase || trailing;
    return Number(value) || sizes.indexOf(value) + 1;
  });
  const expectedDate = form.dates.map(value=>typeof value === "string" && oneReceiptValue(normalizeReceipt(value),receiptDates,receiptDate));
  const expectedClock = oneReceiptValue(normalizeReceipt(form.clock),receiptClocks,receiptClock);
  return date != null && expectedDate.length > 0 && expectedDate.every(value=>value === date) &&
    clock != null && clock === expectedClock && guests > 0 && guests === Number(form.guests);
}
const venue = "([\\p{L}\\d][\\p{L}\\d '&’.-]{0,64}?)";
const end = "(?:,? (?:with )?no deposit)?[.!]?$";
const dinner = new RegExp(
  "^(?:please )?(?:book|reserve) (?:a )?(quiet table|table|dinner) for (one|two|three|four|five|six|seven|eight|nine|ten|[1-9]|10) at " +
    venue +
    " (?:on )?(" +
    day +
    ") at (" +
    time +
    ")" +
    end,
  "iu",
);
const appointment = new RegExp(
  "^(?:please )?(?:book|schedule|arrange) (?:a |an )?(haircut|oil change|tire rotation|bike tune-up|grooming appointment) at " +
    venue +
    " (?:on )?(" +
    day +
    ") at (" +
    time +
    "),? (up to|under) \\$(\\d{1,4}(?:\\.\\d{2})?)" +
    end,
  "iu",
);
export function bookingScript(kind, ownerRequest) {
  if (typeof ownerRequest !== "string" || ownerRequest.length > 400)
    return null;
  if (kind === "dinner") {
    const match = dinner.exec(ownerRequest.trim());
    if (!match) return null;
    const [, table, party, business, date, hour] = match;
    return {
      business,
      script:
        "Please reserve " +
        (table.toLowerCase() === "quiet table" ? "a quiet table" : "a table") +
        " for " +
        party +
        " at " +
        business +
        " on " +
        date +
        " at " +
        hour +
        ". Only confirm that exact reservation with no deposit, booking fee or cancellation fee. If the terms differ, please describe the alternative without booking.",
    };
  }
  const match = appointment.exec(ownerRequest.trim());
  if (!match) return null;
  const [, service, business, date, hour, bound, max] = match;
  return {
    business,
    script:
      "Please book " +
      (/^oil /i.test(service) ? "an " : "a ") +
      service +
      " at " +
      business +
      " on " +
      date +
      " at " +
      hour +
      ", for " +
      (bound.toLowerCase() === "under" ? "less than " : "no more than ") +
      max +
      " dollars total, payable at the visit. Only confirm these terms with no deposit, booking fee or cancellation fee. If the terms differ, please describe the alternative without booking.",
  };
}

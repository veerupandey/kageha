// Read facts and the private chat capability only from authenticated TouchBistro mail.
import { load } from "cheerio";
import moment from "moment-timezone";

export const clean = (value) =>
  String(value ?? "")
    .replace(/\s+/gu, " ")
    .trim();
export const vendorOrigin = "https://www.tbdine.com";

export function chatLink(value) {
  try {
    const url = new URL(value);
    if (
      url.origin === vendorOrigin &&
      !url.username &&
      !url.password &&
      !url.hash &&
      url.pathname === "/reply" &&
      url.searchParams.getAll("data").length === 1 &&
      url.searchParams.get("data") &&
      [...url.searchParams.keys()].every((k) => ["data", "language"].includes(k))
    )
      return url.href;
  } catch {
    /* Missing or invalid vendor link. */
  }
  return null;
}

export function redactChatLinks(text) {
  return text.replace(
    /https?:\/\/(?:www\.)?tbdine\.com\/reply\?[^\s<>]+/gi,
    "the private restaurant chat",
  );
}

function htmlPart(part) {
  if (part.filename) return null;
  if (part.mimeType === "text/html" && part.body?.data?.length <= 700000)
    return Buffer.from(part.body.data, "base64url").toString("utf8");
  for (const child of part.parts || []) {
    const html = htmlPart(child);
    if (html) return html;
  }
}

export function reservationMail(message) {
  const payload = message.payload;
  const header = (name) =>
    payload?.headers?.find((h) => h.name.toLowerCase() === name)?.value || "";
  if (!/^(?:[^<>]*<noreply@tbdine\.com>|noreply@tbdine\.com)$/i.test(header("from").trim()))
    return null;
  const auth = header("authentication-results");
  if (
    !/^mx\.google\.com;/i.test(auth) ||
    !auth
      .split(";")
      .some((s) => /\bdkim=pass\b/i.test(s) && /\bheader\.(?:i=@|d=)tbdine\.com(?:\s|$)/i.test(s))
  )
    return null;
  const subject =
    /^Your reservation at (.{1,120}) (is confirmed|has been modified|has been cancel[l]?ed|is cancel[l]?ed)$/i.exec(
      header("subject"),
    );
  if (!subject) return null;
  const $ = load(htmlPart(payload) || "");
  $("style, script, head").remove();
  const words = [];
  function visit(node) {
    if (node.type === "text") words.push(node.data);
    else for (const child of node.children || []) visit(child);
  }
  visit($("body")[0]);
  const htmlText = clean(words.join(" "));
  const reference = /Confirmation\s*#\s*([A-Za-z0-9-]{3,48})\b/i.exec(htmlText)?.[1];
  const base = {
    id: message.id,
    received: Number(message.internalDate),
    vendor: clean(subject[1]),
    reference,
    original: /is confirmed/i.test(subject[2]),
  };
  if (/cancel/i.test(subject[2])) return { ...base, cancelled: true };
  const parts =
    /\bDate\s+((?:Mon|Tue|Wed|Thu|Fri|Sat|Sun),\s+[A-Z][a-z]{2}\s+\d{1,2})\s+Time\s+(\d{1,2}:\d{2}\s+[AP]M)\s+Party Size\s+(\d+)\s+Guests?\b/i.exec(
      htmlText,
    );
  const name = /of reservation for\s+(.+?)\s+Reserved by:/i.exec(htmlText)?.[1];
  const links = [
    ...new Set(
      $("a")
        .toArray()
        .filter((a) => clean($(a).text()).toLowerCase() === "chat with restaurant")
        .map((a) => chatLink($(a).attr("href"))),
    ),
  ];
  if (!parts || !name || !reference || links.length !== 1 || !links[0])
    return { ...base, incomplete: true };
  return {
    ...base,
    name,
    date: parts[1],
    clock: parts[2].toUpperCase(),
    guests: Number(parts[3]),
    link: links[0],
  };
}

export function reservationIntent(text) {
  if (
    typeof text !== "string" ||
    !/\b(?:restaurant|reservation|booking|table|rescheduled|moved it)\b/i.test(text)
  )
    return null;
  if (!/\b(?:confirm|verify|double.check|check|chat|contact|ask)\b/i.test(text)) return null;
  const directive =
    /(?:^|[.!?,;]\s*|\b(?:and|then|also|so)\s+)(?:(?:can|could|would) you\s+)?(?:please\s+)?(?:just\s+)?(?:(?:confirm|verify|check|chat) (?:it |that )?with|contact|message|text|ask|reach out to)\s+(?:(?:the|our)\s+)?[\p{L}’'-]+/iu;
  const contact =
    directive.test(text) &&
    !/\b(?:if|unless|before you|wait until|instead of|how (?:do|does|would)|what happens|do not|don['’]t|never|without)\b/i.test(
      text.replace(
        /(?:do not|don['’]t) (?:book|modify|change|cancel) (?:anything|the reservation)[.!]?/gi,
        "",
      ),
    );
  const lookup =
    /\b(?:gmail|email|inbox|booking page|reservation status)\b/i.test(text) &&
    /\b(?:rescheduled|moved|existing|verify|confirm|check)\b/i.test(text);
  if (!lookup && (!contact || !/\b(?:confirm|verify|double.check|rescheduled)\b/i.test(text)))
    return null;
  if (/^\s*(?:please\s+)?(?:book|cancel|change|move|reschedule)\b/i.test(text)) return null;
  const readOnly =
    /\b(?:read.only|only check|just check (?:my |the )?(?:email|gmail|booking page)|without (?:contacting|sending)|(?:don['’]t|do not|never) (?:message|text|contact|ask|send|chat))\b/i.test(
      text,
    );
  return contact && !readOnly ? "contact" : "inspect";
}

export function matchesOriginal(mail, record, history, zone) {
  if (!mail.original || mail.incomplete || !mail.reference) return false;
  const knownReference = /\bConfirmation #([A-Z0-9-]+)\b/i.exec(record.confirmation || "")?.[1];
  if (knownReference && knownReference !== mail.reference) return false;
  const confirmation = history.find((e) => e.kind === "confirm")?.note || record.confirmation || "";
  const source = /([A-Za-z]{3,9} \d{1,2}, \d{4}) at (\d{1,2}:\d{2} [AP]M) for (\d+) guests?/i.exec(
    confirmation,
  );
  if (
    !source ||
    !history.some(
      (e) => e.kind === "submit" && e.note.toLowerCase().includes(mail.vendor.toLowerCase()),
    )
  )
    return false;
  const day = moment.tz(source[1], ["MMM D, YYYY", "MMMM D, YYYY"], "en", true, zone);
  return (
    day.isValid() &&
    day.locale("en").format("ddd, MMM D") === mail.date &&
    mail.clock === source[2] &&
    mail.guests === Number(source[3])
  );
}

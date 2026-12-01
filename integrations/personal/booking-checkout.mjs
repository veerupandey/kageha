import { createHmac } from "node:crypto";

export function isCheckoutApproval(decision) {
  if (!["browser_click","browser_press"].includes(decision?.action)) return false;
  const label = /using observed control (.+)$/i.exec(decision.detail || "")?.[1] || "";
  return /\b(?:confirm|submit|pay|purchase|finalize|complete (?:my |the )?(?:booking|reservation)|book now|reserve now)\b/i.test(label);
}

export function checkoutStopRequested(db, task) {
  return Number.isSafeInteger(task) && task > 0 &&
    !!db.prepare("SELECT 1 FROM commands WHERE task=? AND kind='cancel' LIMIT 1").get(task);
}

export function checkoutStopReply(status) {
  if (!status) return null;
  if (status.state === "confirmed")
    return "The vendor confirmed errand #" + status.errand + ". To request a cancellation, text “Cancel errand #" + status.errand + "”.";
  const booking = status.errand ? " for errand #" + status.errand : "";
  return "The vendor may already have received the booking" + booking + ". I’ll keep checking its status.";
}

export function checkoutUrl(detail) {
  const raw = /^browser_(?:fill|check|press|click) on (https:\/\/www\.tbdine\.com\/book\/restaurant\/[a-z0-9-]+\?[^\s#]+) using observed control /.exec(detail || "")?.[1];
  if (!raw) return null;
  const params = new URL(raw).searchParams;
  return ["date","time","people"].every(k => params.getAll(k).length === 1) ? raw : null;
}

// The browser hashes the whole visible body and extracts the terms before shortening its preview.
export function checkoutObservation(result) {
  const body = result?.matches?.items?.find(i=>i.tag === "body" && i.visible && i.text?.includes("Complete my reservation") && /^[a-f0-9]{64}$/.test(i.visible_text_sha256));
  const o = result?.observation;
  if (!body || !o?.url || !o.target_id || !o.document_id) return null;
  if (!checkoutUrl("browser_click on " + o.url + " using observed control Complete reservation")) return null;
  const offer = /Complete my reservation\s+([A-Za-z]{3,9} \d{1,2}, \d{4}) at (\d{1,2}:\d{2} [AP]M) for (\d+) guests?\b/i.exec(body.text);
  if (!offer) return null;
  const u = new URL(o.url);
  const date = new Date(u.searchParams.get("date") + "T12:00:00Z");
  if (!Number.isFinite(date.getTime())) return null;
  const dateFmt = month=>date.toLocaleDateString("en-US",{month,day:"numeric",year:"numeric",timeZone:"UTC"});
  const [hour,minute] = (u.searchParams.get("time") || "").split(":");
  const clock = (Number(hour)%12||12)+":"+minute+" "+(Number(hour)>=12?"PM":"AM");
  const vendor = u.pathname.split("/").at(-1).replaceAll("-"," ").toLowerCase();
  if (!body.text.toLowerCase().includes(vendor) || ![dateFmt("short"),dateFmt("long")].includes(offer[1]) ||
      clock !== offer[2] || u.searchParams.get("people") !== offer[3]) return null;
  return {url:o.url,tab:o.target_id,document:o.document_id,digest:body.visible_text_sha256,
    checked:body.selected_checkboxes,vendor,dates:[dateFmt("short"),dateFmt("long")],clock,guests:offer[3],
    terms: Array.isArray(body.checkout_material_terms) && body.checkout_material_terms.length <= 12 &&
      body.checkout_material_terms.every(term=>typeof term === "string" && term.trim() && term.length <= 300)
      ? body.checkout_material_terms : null};
}

const normalizedText = text=>text.normalize("NFKC").toLowerCase().replace(/[’‘]/g,"'").replace(/\s+/g," ").trim();
const money = /(?:[$€£]\s*\d[\d,.]*|\b(?:cad|usd|eur|gbp)\s+\d[\d,.]*|\b\d[\d,.]*\s*(?:cad|usd|eur|gbp|dollars?)\b)/gi;
const amounts = text=>[...text.matchAll(money)].map(([value])=>value.replace(/\s+/g,"").replace(/[.,]+$/,""));

export function proposalMatches(form, note) {
  if (!form?.terms || typeof note !== "string") return false;
  const disclosure = normalizedText(note);
  const text = disclosure.replace(/([ap])\.m\./g,"$1m");
  const terms = form.terms.map(normalizedText);
  const checkoutAmounts = new Set(terms.flatMap(amounts));
  const word = ["","one","two","three","four","five","six","seven","eight","nine","ten","eleven","twelve"][Number(form.guests)];
  const size = "(?:" + form.guests + (word ? "|" + word : "") + ")";
  return text.includes(form.vendor) && form.dates.some(d=>text.includes(d.toLowerCase())) &&
    text.includes(form.clock.toLowerCase()) && new RegExp("\\b(?:" + size + " (?:guests?|people)|(?:party of|table for|for) " + size + ")\\b","i").test(text) &&
    terms.every(term=>disclosure.includes(term)) && amounts(disclosure).every(amount=>checkoutAmounts.has(amount));
}

export function checkoutReview(value, url) {
  if (!value || value.url !== url || typeof value.tab !== "string" || !value.tab ||
      typeof value.document !== "string" || !value.document ||
      !/^[a-f0-9]{64}$/.test(value.digest ?? "") || !Array.isArray(value.checked) ||
      value.checked.length > 32 || new Set(value.checked).size !== value.checked.length ||
      !value.checked.every(box=>typeof box === "string" && /^[\w:.-]{1,180}$/.test(box))) return null;
  return {...value,checked:[...value.checked].sort()};
}

export function proposalNarrative(form, note) {
  return form.terms.reduce((text,term)=>text.replaceAll(normalizedText(term),""),normalizedText(note));
}

export const sameCheckout = (a,b)=>!!a && !!b && ["url","tab","document","digest"].every(key=>a[key] === b[key]);

export function checkoutAuthorization(token, task, approval, review) {
  return createHmac("sha256",token).update(JSON.stringify([
    "personal-checkout-v1",approval,task.session,task.turn,review.url,review.tab,review.document,review.digest,review.checked,
  ])).digest("hex");
}

export function requiredConsent(observation, label) {
  const items = observation?.matches?.items || [];
  const matches = items.filter(item => item.tag === "input" && item.type === "checkbox" &&
    item.visible && !item.disabled && item.required && item.id &&
    (item.ref === label || "#" + item.id === label || item.associated_labels?.includes(label)));
  if (matches.length !== 1) return null;
  const item = matches[0];
  const text = (item.associated_labels || []).join(" ");
  return /\b(?:terms|privacy|consent)\b/i.test(text) &&
    !/\b(?:promotions?|marketing|newsletter|offers|opt in|updates|subscribe)\b/i.test(text) ? item.id : null;
}

export function contactMatches({question,answer,extra}, label, tag, token, turn, url) {
  const nameField = {"First name*":"first name","Last name*":"last name","Email*":"email","Phone*":"phone"}[label];
  if (!token || !tag || !nameField || !/\b(?:name|e-?mail|phone)\b/i.test(question)) return false;
  if (!/\b(?:booking|reservation|submit|table)\b/i.test(question)) return false;
  if (/\b(?:no|never|do not|don['’]t|not|instead|cancel|stop|only|except)\b/i.test(answer)) return false;
  const pieces = answer.split(/[,;\n]+/).map(t=>t.trim()).filter(Boolean);
  const emails = pieces.filter(t=>/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(t));
  const phones = pieces.filter(t=>/^\+?[\d() .-]{7,22}$/.test(t));
  let values = [];
  if (label === "Email*" && /e-?mail/i.test(question) && emails.length === 1) values = emails;
  if (label === "Phone*" && /phone/i.test(question) && phones.length === 1) {
    const digits = phones[0].replace(/\D/g,"");
    values = [phones[0],digits];
    if (/^1\d{10}$/.test(digits)) values.push(digits.slice(1),"+"+digits);
    if (/^\d{10}$/.test(digits)) values.push("+1"+digits);
  }
  const names = pieces.filter(t=>!/^yes(?: please)?$/i.test(t) && /^[\p{L}][\p{L} ’'-]{0,79}$/u.test(t));
  if (names.length === 1 && /name/i.test(question)) {
    const parts = names[0].split(/\s+/);
    if (parts.length === 2) values = label === "First name*" ? [parts[0]] : label === "Last name*" ? [parts[1]] : values;
    if (parts.length === 1 && label === "Last name*" && /last name/i.test(question)) values = names;
    if (parts.length === 1 && label === "First name*" && /last name/i.test(question) && extra) values=[extra];
  }
  return values.some(v=>createHmac("sha256",token).update(JSON.stringify([turn,url,label,v])).digest("hex")===tag);
}

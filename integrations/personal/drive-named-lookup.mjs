const quoted = '(?:"([^"\\r\\n]+)"|“([^”\\r\\n]+)”)';
const drive = '(?:(?:my|our|the)\\s+)?(primary\\s+)?Google Drive(?:\\s+account)?';
const file = '(?:an? |the )?file (?:named|called|with the name)(?: exactly)? ';
const intoDrive = new RegExp(`\\b(?:find|locate|check for|look for|search for) (?:me )?${file}${quoted} (?:in|on) ${drive}\\b`,"gi");
const fromDrive = new RegExp(`\\b(?:search|check|look in|search in) ${drive} for ${file}${quoted}`,"gi");
const linkRequest = /^(?:[,;.!?\s]+)?(?:(?:and|then|please)\s+)*(?:(?:send|give|show|share) (?:me )?(?:its|the|a) (?:file |Drive )?link[.!?]*)?$/i;
const extraDriveWork = /\b(?:contents?|download|summarize|rename|delete|move|share it|open it|read it|edit it|compare it|copy it|export it|file named|file called)\b|^\s*(?:or|as well as|and a file)\b/i;
const neutralLead = /^(?:please|(?:can|could|would) you(?: please)?)?$/i;
const clauseBoundary = /(?:[.!?;]|(?:^|\s)(?:and|then)(?: please)?)$/i;

export function namedDriveLookup(text) {
  if (typeof text !== "string" || (text.match(/\bGoogle Drive\b/gi) || []).length !== 1) return null;
  const matches = [
    ...Array.from(text.matchAll(intoDrive), match=>({match,name:match[1] ?? match[2],primary:!!match[3]})),
    ...Array.from(text.matchAll(fromDrive), match=>({match,name:match[2] ?? match[3],primary:!!match[1]})),
  ];
  if (matches.length !== 1) return null;
  const {match,name,primary} = matches[0];
  if (!name.trim() || Buffer.byteLength(name)>256 || /[\x00-\x1f\x7f]/.test(name)) return null;
  const before = text.slice(0,match.index).trim();
  const after = text.slice(match.index+match[0].length).trim();
  const direct = neutralLead.test(before) && linkRequest.test(after);
  if (!direct && ((!neutralLead.test(before) && !clauseBoundary.test(before)) ||
      extraDriveWork.test(before) || extraDriveWork.test(after) ||
      !/\b(?:Gmail|Google Calendar|Zoho Mail|Outlook|convert|calculate)\b/i.test(before+" "+after))) return null;
  return {name,primary,direct,countsOnly:/\b(?:only (?:the |two )?match counts|two match counts|how many matches)\b/i.test(text)};
}

export async function readNamedDrive(api, name, authorization) {
  try {
    const reply = await api("/api/integrations/google-drive/exact-name",{name,...(authorization && {authorization_id:authorization})});
    if (reply?.state === "reconnect") return {state:"reconnect"};
    if (reply?.state === "ok" && typeof reply.complete === "boolean" && Array.isArray(reply.ids) &&
        reply.ids.length <= 100 && new Set(reply.ids).size === reply.ids.length &&
        reply.ids.every(id=>typeof id === "string" && /^[a-z0-9_-]{1,256}$/i.test(id)))
      return {state:"ok",complete:reply.complete,ids:reply.ids};
  } catch {}
  return {state:"unavailable"};
}

export function namedDriveText(lookup, result) {
  if (result.state !== "ok") return "I couldn’t verify the exact Google Drive lookup.";
  const quantity = result.ids.length;
  const matches = quantity === 1 ? "exact match" : "exact matches";
  const name = lookup.countsOnly ? "" : ` for “${lookup.name}”`;
  const summary = result.complete ? `Google Drive found ${quantity || "no"} ${matches}${name}.` :
    `Google Drive returned an incomplete search${name}. At least ${quantity} ${matches} came back, and I couldn’t verify the full count.`;
  if (lookup.countsOnly || !quantity) return summary;
  const links = result.ids.slice(0,5).map(id=>`https://drive.google.com/file/d/${id}/view`);
  if (quantity>links.length) links.push(`Showing ${links.length} links.`);
  return summary+"\n"+links.join("\n");
}

const subjects = "tin|whisk|box|bag|pouch|bottle|label|packaging|bowl";
const photo = "photo|photograph|picture|image|packshot";
const host = /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?$/i;
const modifiers = "same|saved|verified|original|official|exact|actual|previous|earlier|existing|new|latest|updated|different|replacement|current";
const articleAndModifiers = new RegExp(`^(?:the |an? )?(?<modifiers>(?:(?:${modifiers}) )*)`, "i");
const named = /^(?:"([^"]{1,180})"|“([^”]{1,180})”) (?:matcha )?/i;
const validTitle = /^[\p{L}\p{N}][\p{L}\p{M}\p{N} &'’.,+()/_®™-]*$/u;
const item = new RegExp(`^(${subjects})(?: (${photo}))?$`, "i");
const photoFirst = new RegExp(`^(?:${photo}) of (?:the )?`, "i");
const productPhrase = new RegExp(`\\b(?:${subjects}) (?:${photo})\\b`, "i");
const lead = /^(?:(?:please|also|then|now|actually|instead)[, ]+|(?:can|could|would) you +)*(?:use|reuse) +/i;
const ownerToken = /"[^"\n]*"|“[^”\n]*”|(?<boundary>\n|(?<=[.!?;])\s+|,\s*(?=(?:(?:and|then|also|please) +)*(?:use|reuse|keep|preserve|make|animate|render|create|turn)\b)|\s+(?:and|then)\s+(?=(?:please +)?(?:use|reuse|keep|preserve|make|animate|render|create|turn)\b))/gi;
const packaging = / (?:(?:as (?:the |an? )?(?:separate )?)|for (?:the )?)packaging(?: reference)?(?: only)?$/i;
const saved = /(?: that)? (?:you|we|i) (?:(?:already (?:have|saved|verified|found|downloaded))|(?:have already (?:saved|verified|found|downloaded)))$/i;
const savedWord = /\b(?:same|saved|verified|previous|earlier|existing)\b/i;
const freshWord = /\b(?:new|latest|updated|different|replacement|current)\b/i;
const forbidden = new RegExp(`\\b(?:do not|don['’]t|never) (?:use|reuse) (?:the |an? )?(?:(?:${modifiers}) )*` +
  `(?:(?:"[^"]{1,180}"|“[^”]{1,180}”) )?(?:${subjects}|product (?:${photo}))(?![\\w-])|` +
  `\\b(?:instead of|without|not) (?:the |an? )?(?:(?:${modifiers}) )*(?:${subjects}) (?:${photo})\\b`, "i");
const sceneItem = /^(?:the |an? |my |your |our )?(?:(?:same|saved|approved|existing|final|current) )*(?:previews?|scenes?|slides?|carousels?|videos?|clips?|frames?|backgrounds?|backdrops?|setups?|shots?|lighting|composition|camera|captions?)\b/i;
const ambiguous = () => ({ambiguous:true,standalone:false});

function ownerClauses(text) {
  if (typeof text !== "string") return [];
  let fence;
  const lines = [];
  for (const line of text.split(/\r?\n/)) {
    if (/^\s*>/.test(line)) continue;
    const marker = /^\s*(`{3,}|~{3,})/.exec(line)?.[1];
    if (marker) {
      if (!fence) fence = marker;
      else if (marker[0] === fence[0] && marker.length >= fence.length) fence = undefined;
    } else if (!fence) lines.push(line);
  }
  const active = lines.join("\n");
  const clauses = [];
  let start = 0;
  for (const token of active.matchAll(ownerToken)) {
    if (!token.groups.boundary) continue;
    clauses.push(active.slice(start,token.index));
    start = token.index + token[0].length;
  }
  clauses.push(active.slice(start));
  return clauses.map(clause=>clause.trim().replace(/[.!?;,]+$/, "")).filter(Boolean);
}

function sourceUrl(value) {
  if (/[\\@#<>"'`\x00-\x20]/.test(value)) return null;
  const raw = /^https:\/\//i.test(value) ? value : "https://" + value;
  const authority = raw.slice(8).split(/[/?]/,1)[0];
  if (!host.test(authority) || /\.(?:localhost|local|internal)$/i.test(authority)) return null;
  try {
    const url = new URL(raw);
    return url.protocol === "https:" && url.hostname === authority.toLowerCase() ? url : null;
  } catch {
    return null;
  }
}

function directive(clause) {
  const verb = lead.exec(clause);
  if (!verb) return null;
  let body = clause.slice(verb[0].length).replace(packaging, "");
  const from = / (?:from|on|via) (\S+)$/i.exec(body);
  const source = from ? sourceUrl(from[1]) : null;
  if (from) body = body.slice(0,from.index);
  const existing = saved.exec(body);
  if (existing) body = body.slice(0,existing.index);
  const prefix = articleAndModifiers.exec(body);
  body = body.slice(prefix[0].length);
  const before = photoFirst.exec(body);
  if (before) body = body.slice(before[0].length);
  const name = named.exec(body);
  const title = name ? name[1] ?? name[2] : null;
  if (name) body = body.slice(name[0].length);
  const match = item.exec(body);
  const fresh = freshWord.test(prefix.groups.modifiers);
  if (!match || (before && match[2]) || (!before && !match[2] && !fresh && !(existing && /^tin$/i.test(match[1])))) return null;
  if (from && !source || title && (!validTitle.test(title) || title.trim() !== title)) return {invalid:true};
  if (!(source || title || existing || fresh || savedWord.test(prefix.groups.modifiers) || /\breuse\b/i.test(verb[0]))) return null;
  return {subject:match[1].toLowerCase(),title,source,fresh};
}

export function savedProductReference(text) {
  const clauses = ownerClauses(text);
  const parsed = clauses.map(directive);
  const matches = parsed.filter(Boolean);
  if (!matches.length) return null;
  const conflict = clauses.some((clause,index)=>forbidden.test(clause) ||
    !parsed[index] && lead.test(clause) && productPhrase.test(clause)) || matches.length > 1;
  if (conflict) return ambiguous();
  const [reference] = matches;
  return reference.invalid ? null : {...reference,standalone:clauses.length === 1};
}

const directPhotoQuestion = /^(?:(?:to (?:continue|finish)\b[^.!?\n]{1,70}[,:]\s*)?(?:(?:can|could|would|will) you (?:please )?|please )?(?:send|provide|upload|attach|share|give|point me to)\b|(?:do you have|where (?:is|can I (?:find|get))|I (?:still )?need)\b)/i;
const subjectBeforePhoto = new RegExp(`\\b(${subjects}) (?:${photo})\\b`, "gi");
const subjectAfterPhoto = new RegExp(`\\b(?:${photo}) (?:of|showing|featuring) [^.!?;\\n]{0,95}?\\b(${subjects})\\b`, "gi");
const questionModifiers = /^(?:(?:me|the|an?|our|your|that|this|exact|official|real|actual|original|saved|verified|high-resolution|full-resolution|matching|current) )*/i;

function requestedProductTitle(request, subject) {
  const quoted = /"([^"\n]{1,180})"|“([^”\n]{1,180})”/.exec(request);
  const tail = request.slice(directPhotoQuestion.exec(request)[0].length).trim();
  const afterPhoto = new RegExp(`\\b(?:${photo}) (?:of|showing|featuring) ([^.!?;\\n]{0,95}?)\\b${subject}\\b`,"i").exec(tail)?.[1];
  const beforePhoto = new RegExp(`^([^.!?;\\n]{0,95}?)\\b${subject} (?:${photo})\\b`,"i").exec(tail)?.[1];
  const title = (quoted?.[1] ?? quoted?.[2] ??
    (afterPhoto ?? beforePhoto ?? "").replace(questionModifiers,"").replace(/\s+matcha\s*$/i,"")).trim();
  return title && validTitle.test(title) ? title : null;
}

export function pendingProductQuestion(question) {
  const clauses = ownerClauses(question);
  const matches = clauses.filter(clause => directPhotoQuestion.test(clause));
  if (matches.length !== 1) return null;
  const [ask] = matches;
  const request = ask.split(/\b(?:so (?:I|we) can|to (?:preserve|keep|finish|continue)|alongside|together with)\b/i, 1)[0];
  if (/\b(?:approve|authorize|purchase|pay|phone number|email address|attachment set|upload all)\b/i.test(request) ||
      /\b(?:and|or)\s+(?:send|upload|provide|attach|share|confirm|enter)\b/i.test(request) ||
      /\b(?:and|or)\s+(?:(?:an?|the|your|its|current|existing|saved|original|official)\s+)*(?:images?|photos?|pictures?|videos?|clips?|previews?|slides?|files?)\b/i.test(request)) return null;
  const seen = new Set([...request.matchAll(subjectBeforePhoto), ...request.matchAll(subjectAfterPhoto)]
    .map(match => match[1].toLowerCase()));
  if (seen.size !== 1) return null;
  const [subject] = seen;
  return {subject,title:requestedProductTitle(request,subject)};
}

export function pendingProductReference(question, answer) {
  if (typeof answer !== "string") return null;
  const requested = pendingProductQuestion(question);
  if (!requested) return null;
  const {subject,title} = requested;
  const reference = savedProductReference(answer);
  if (reference?.standalone && !reference.ambiguous && reference.subject === subject)
    return {...reference,title:reference.title ?? title};
  const bare = answer.trim().replace(/^(?:it(?:['’]s| is) (?:from|on)|(?:from|on|at))\s+/i, "").replace(/[.!?]+$/, "");
  const source = sourceUrl(bare);
  if (!source) return null;
  return {subject,title,source,standalone:true,fresh:false};
}

export function changesSavedProduct(text, subject) {
  if (typeof subject !== "string" || !new RegExp(`^(?:${subjects})$`,"i").test(subject)) return false;
  const directSubject = new RegExp(`\\b${subject}\\b`, "i");
  const endsWithSubject = new RegExp(`\\b${subject}$`, "i");
  const genericProduct = new RegExp(`^product (?:${photo})\\b`, "i");
  const changes = /^(?:(?:please|now|actually|instead|then)[, ]+)*(?:switch to|change|replace|swap|update|use) +/i;
  return ownerClauses(text).some(clause=>{
    const reference = directive(clause);
    if (reference?.fresh && reference.subject === subject.toLowerCase()) return true;
    if (forbidden.test(clause) && directSubject.test(clause)) return true;
    const verb = changes.exec(clause);
    if (!verb) return false;
    const target = clause.slice(verb[0].length).split(/\s+(?:beside|behind|near|including|keeping)\b/i,1)[0];
    if (sceneItem.test(target)) return false;
    if (/\b(?:sku|variant)\b/i.test(target) && (directSubject.test(target) || /\bproduct (?:photo|image|picture)\b/i.test(target))) return true;
    const replaces = /\b(?:switch to|change|replace|swap|update) +$/i.test(verb[0]);
    const prefix = articleAndModifiers.exec(target);
    return (replaces || freshWord.test(prefix.groups.modifiers)) &&
      (genericProduct.test(target.slice(prefix[0].length)) || directSubject.test(target) &&
        (productPhrase.test(target) || endsWithSubject.test(target)));
  });
}

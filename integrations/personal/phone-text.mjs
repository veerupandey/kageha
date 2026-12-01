import { marked } from "marked";
import { whatsappText } from "../channels/whatsapp.mjs";

export const wantsSource = request =>
  /\b(?:raw|source)\s+(?:mermaid|markdown|code)|\b(?:mermaid|markdown)\s+(?:source|code)\b/i.test(request);

const visualVerb = /(?:^|[.!?]\s+)\s*(?:now\s+)?(?:(?:please|(?:can|could|would) you)\s+)*(?:show|send|give|make|draw|create|generate|render|attach)\s+(?!(?:me\s+)?how to\b)[^.!?\n]{0,90}\b(?:pictures?|images?|illustrations?|diagrams?|photos?|flowcharts?|sketch(?:es)?)\b/i;
const drawReferent = /^(?:please |(?:can|could|would) you )?(?:draw|illustrate) (?:it|that|this)(?: please)?[.!?]*$/i;
const approvalCondition = /\b(?:when|once|after) (?:i|we) (?:say [“"']?go\b|give (?:you )?the go[- ]ahead\b|approve (?:it|the plan)\b)/i;
const approvalWait = /\bwait (?:for (?:my|our) (?:approval|go[- ]ahead)|until (?:i|we) (?:say [“"']?go|approve))\b(?=\s*(?:[.!?,]|$|before (?:attach|creat|send|generat|mak|start|render|draw|edit)))/i;
const planOnly = /\b(?:for now[, ]+|first[, ]+)(?:just |only )?(?:confirm|outline|describe|propose) (?:the|a|your) plan\b[^.!?\n]{0,40}\bwait\b/i;

export function awaitsVisualApproval(request) {
  return approvalCondition.test(request) || approvalWait.test(request) || planOnly.test(request);
}

function visualRequestForTurn(request, afterApproval) {
  const condition = approvalCondition.exec(request);
  if (afterApproval) {
    if (!condition) return request;
    const before = request.slice(0,condition.index);
    const after = request.slice(condition.index + condition[0].length);
    const startsClause = !before.trim() || /[.!?,]\s*(?:and\s+)?$/i.test(before) || /^[\s'”"]*[:,—]/.test(after);
    return startsClause ? after.replace(/^[\s,.:;'”"—]+/, "") : request;
  }
  const hold = condition || approvalWait.exec(request) || planOnly.exec(request);
  if (!hold) return request;
  const beforeApproval = request.slice(0,hold.index);
  return /\b(?:now|right away|immediately)\b/i.test(beforeApproval) ? beforeApproval : "";
}

export function wantsPicture(request, {afterApproval = false} = {}) {
  request = visualRequestForTurn(request,afterApproval);
  return !wantsSource(request) &&
    !/\b(?:text[- ]only|without (?:any )?(?:pictures?|images?|diagrams?)|no (?:pictures?|images?|diagrams?))\b/i.test(request) &&
    (visualVerb.test(request) || drawReferent.test(request));
}

export function pictureFollowup(request) {
  return wantsPicture(request) &&
    (drawReferent.test(request) || /^(?:now\s+)?(?:(?:please|(?:can|could|would) you)\s+)*(?:show|give|send)(?: me)? (?:(?:it|that|this) (?:as|with|in) )?(?:(?:one|a|an|with|simple|quick) ){0,5}(?:picture|image|illustration|diagram|sketch)(?: please)?[.!?]*$/i.test(request));
}

const visualOutput = /\b(?:previews?|pictures?|images?|photos?|slides?|carousels?|animations?|videos?|frames?|illustrations?|posters?|banners?|graphics?)\b/i;
const existingVisual = /^(?:use|edit|revise|update|adjust|fix|finish|rework|start from|work from|build on)\s+(?:the|this|that|these|those)\s+(?:(?:same|current|existing|saved|latest|agreed)\s+)?(?:previews?|pictures?|images?|photos?|slides?|carousels?|frames?|illustrations?|posters?|banners?|graphics?)\b/i;
const visualFeedback = /\b(?:previews?|pictures?|images?|photos?|slides?|frames?)\b[^,\n]{0,140},\s*(?:please\s+)?(?:use|add|remove|swap|replace|change|move|make)\b/i;
const visualQualityComplaint = /^(?:(?:no|actually|still)[, ]+)*(?:(?:the|these|those|your|our)\s+)?(?:product\s+)?(?:previews?|pictures?|images?|photos?|slides?|frames?|cutouts?)\s+(?:(?:do not|don['’]t)\s+(?:blend|match|fit)|(?:are|look|seem|feel)\s+(?:(?:still|so|really|very|too)\s+)*(?:bad|blurry|fake|pasted|misaligned|not (?:clean|blended|aligned)))\b/i;
const referenceOnly = /^(?:what|which|who|where|when|why|how|explain|describe|review|compare|research|investigate|check|look (?:at|into)|plan|outline|suggest|recommend|find|(?:use|ask|have) [^.!?\n]{0,60}\b(?:sub[- ]?)?agents? (?:to )?(?:research|investigate|look into))\b/i;
const textOnly = /\b(?:text[- ]only|caption only|no images?|without (?:any )?images?|(?:as|in) plain text)\b|^(?:(?:give|send|show) (?:me )?)?(?:just|only) (?:the )?(?:captions?|copy|text|outline)\b/i;

export const hasVisualQualityFeedback = text => visualQualityComplaint.test(text.trim());

export function revisesVisual(request, linkedObjective = "") {
  const instruction = request.trim().replace(/^(?:(?:now|please|(?:can|could|would) you)\s+)*/i,"");
  const edit = instruction.replace(/^(?:actually|instead)[, ]+/i,"");
  if (referenceOnly.test(edit) || textOnly.test(edit)) return false;
  if (wantsSavedMotion(request) || existingVisual.test(edit) ||
      (visualOutput.test(instruction) && /\b(?:keep|retain|preserve)\b[^.!?\n]{0,160}\b(?:same|consistent|unchanged)\b/i.test(instruction)))
    return true;
  return visualOutput.test(linkedObjective) &&
      (visualFeedback.test(instruction) || hasVisualQualityFeedback(instruction) || editedSlidePositions(instruction) !== null ||
      /^(?:(?:actually|instead)[, ]+\S|(?:add|remove|swap|replace|change|move|make (?:it|that))\b|go(?: please)?[.!]*$|go ahead and carry out the plan we just agreed on\b)/i.test(instruction));
}

const ordinalSlides = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
const cardinalSlides = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
const slideQualifier = "(?:(?:the|our|my|saved|final|current|latest|existing|original|approved|same|exact)\\s+)";
const wordPosition = `(?:${ordinalSlides.join("|")}|last)`;
const ordinalPosition = `(?:${wordPosition}|\\d+(?:st|nd|rd|th))`;
const digits = "#?\\d+(?:\\.\\d+|st|nd|rd|th)?";
const cardinalPosition = `(?:${cardinalSlides.join("|")})(?!\\s+(?:hundred|thousand|million|billion)\\b)`;
const numericPosition = `(?:${wordPosition}|${cardinalPosition}|-?${digits})`;
const positionJoin = "(?:\\s*,\\s*(?:and\\s+)?|\\s+(?:and|or|through|to)\\s+|\\s*[-–—]\\s*)";
const beforeSlide = new RegExp(`\\b(${ordinalPosition}(?:${positionJoin}${ordinalPosition})*)\\s+(?:of\\s+)?${slideQualifier}{0,5}slides?\\b`, "gi");
const afterSlide = new RegExp(`\\b${slideQualifier}{0,5}slides?\\s+(?:numbers?\\s+)?(${numericPosition}(?:${positionJoin}(?:slides?\\s+)?${numericPosition})*)(?![\\p{L}\\p{N}%])`, "giu");
const slideSource = /\b(?:from|use|using|animate|based on|start(?:ing)? with|begin(?:ning)? with|turn|convert|choose|select|take|switch to)\s+(?:(?:the|this|that|our|my|only|exactly|just)\s+){0,5}$/i;
const slideEdit = /\b(?:fix|edit|revise|update|replace|retouch|correct|redo|redesign)\s+(?:[^.!?\n]{1,55}\s+(?:on|in)\s+)?(?:(?:the|this|that|our|my|only|exactly|just)\s+){0,5}$/i;
const rangeJoin = /^(?:through|to|[-–—])$/i;
const positionTerms = new RegExp(`${digits}|[a-z]+|[-–—]`,"g");

function slidePositions(request, pattern) {
  const matches = [...request.matchAll(beforeSlide),...request.matchAll(afterSlide)]
    .filter(match => {
      const prefix = request.slice(0,match.index);
      const source = pattern.exec(prefix);
      return source && !/\b(?:not|never|don['’]t)\s*$/i.test(prefix.slice(0,source.index));
    }).sort((left,right) => left.index - right.index);
  if (!matches.length) return null;
  const positions = [];
  for (const match of matches) {
    if (/(?:^|[,–—-]|\b(?:and|or|through|to))\s*-#?\d/i.test(match[1])) return [];
    const parts = match[1].toLowerCase().match(positionTerms);
    let range = false;
    let extended = false;
    for (const part of parts) {
      if (part === "or") return [];
      if (part === "and" || /^slides?$/.test(part)) continue;
      if (rangeJoin.test(part)) {
        if (extended) return [];
        range = true;
        continue;
      }
      const wordNumber = (ordinalSlides.indexOf(part)+1) || (cardinalSlides.indexOf(part)+1);
      const position = part === "last" ? "last" : wordNumber || Number(part.replace(/^#|(?:st|nd|rd|th)$/g,""));
      if (range) positions.at(-1)[1] = position;
      else positions.push([position,position]);
      extended = range;
      range = false;
    }
  }
  return positions;
}

export const savedSlidePositions = request => slidePositions(request,slideSource);
export const editedSlidePositions = request => slidePositions(request,slideEdit);

export function wantsSavedMotion(request) {
  if (/^\s*(?:now\s+)?(?:(?:please|(?:can|could|would) you)\s+)*animate\s+(?:this|that|these|those|it|them|the (?:previews?|slides?|images?|photos?|pictures?|frames?|carousel))\b/i.test(request)) return true;
  return !/^\s*(?:please\s+)?(?:(?:can|could|would) you (?:explain|show|tell)(?: me)? )?(?:what|which|why|how|don.t|do not)\b/i.test(request) &&
    /\b(?:animate|turn|convert|make|render|create|generate|produce|export|give|send|deliver|want|need)\b/i.test(request) &&
    /\b(?:animate|animated|animations?|motion|videos?|mp4s?|gifs?|clips?|reels?)\b/i.test(request) &&
    /\b(?:previews?|pictures?|images?|photos?|slides?|carousel|frames?)\b/i.test(request) &&
    (/\b(?:saved|existing|previous|earlier|original|these|those|same)\b/i.test(request) || savedSlidePositions(request) !== null);
}

const actionVerb = "(?:whisk|stir|pour|blink|smile|walk|run|dance|wave|sway|swirl|steam|bubble|melt|flutter|" +
  "rotate|turn|wag|reach|lift|shake|roll|nod|fall|fly|jump|slide|spin|open|close|sip|slice|flow|drip)";
const actionParticiple = "(?:whisking|stirring|pouring|blinking|smiling|walking|running|dancing|waving|swaying|" +
  "swirling|steaming|bubbling|melting|fluttering|rotating|turning|wagging|reaching|lifting|shaking|rolling|" +
  "nodding|falling|flying|jumping|sliding|spinning|opening|closing|sipping|slicing|flowing|dripping)";
const actionRequest = new RegExp("\\b(?:show|showing|depict|depicting|animate|make|have|let|want|need|see|with|of|actual|visible|real)\\b" +
  "[^.!?;\\n]{0,72}\\b" + actionParticiple + "\\b", "i");
const actorAction = new RegExp("\\b(?:she|he|they|her|him|them|woman|man|person|character|dog|cat|hands?|whisk|liquid|steam) " +
  "(?:(?:to|should|will|visibly|actually) )*" + actionVerb + "s?\\b", "i");
const actionCommand = new RegExp("^(?:(?:actually|instead|please|now)[, ]+)*" + actionVerb +
  "\\s+(?:the|this|that|her|his|their|our)\\b", "i");
const subjectMovement = /\b(?:(?:actual|real|visible|natural|local|in-scene) (?:subject |object |hand |character )?(?:motion|movement)|(?:hand|hands|whisk|person|woman|man|character|dog|cat|animal|steam|liquid|object|subject) (?:actually |visibly |physically |naturally )?(?:mov(?:e|es|ing|ement)|motion)|(?:animate|move) (?:her|his|their|the) (?:hands?|whisk|person|woman|man|character|dog|cat|animal|steam|liquid|object|subject))\b/i;
const onlyCamera = /\b(?:(?:only|just) (?:a |an |the )?(?:[\d.%–-]+ )?(?:camera (?:move(?:ment)?|push(?:-in)?|pan|zoom)|pan(?:ning)?|zoom(?:ing)?)|(?:camera[ -]only|no (?:in-scene|subject|object|hand|character) (?:motion|movement))|(?:keep|leave) (?:the |her |his |their )?(?:scene|subjects?|objects?|hands?|whisk|foreground) (?:completely )?(?:still|static|frozen))\b/i;
const excludesAction = /\b(?:do not|don['’]t|never|avoid|without|no) (?:actual |real |visible |any |the )?(?:whisking|stirring|pouring|subject movement|subject motion)\b/i;
export const localVideoRenderingOnly = /\b(?:offline|local[ -]only|(?:no|without) (?:a |an |any |new )?(?:download|uploads?|cloud|network|(?:media[- ]?)?provider|external service)|(?:only|exclusively)\b[^.!?;\n]{0,48}\b(?:ffmpeg|locally)|(?:ffmpeg|locally) only|(?:keep|leave)\b[^.!?;\n]{0,75}\b(?:on this device|on (?:my|this) (?:computer|mac)|in the local workspace)|(?:do not|don['’]t|never) (?:send|upload|call|use)\b[^.!?;\n]{0,90}\b(?:anywhere|externally|outside|gemini|google|cloud|external service|provider))\b/i;

// Exact owner directions distinguish a scene action from a move of the camera.
// A later camera-only correction supersedes an earlier action requirement.
export function requiresSceneMotion(request) {
  let required = false;
  for (const line of request.split("\n")) {
    if (/^\s*>/.test(line)) continue;
    for (const raw of line.split(/(?<=[.!?;])\s+/u)) {
      const clause = raw.trim();
      if (!clause || referenceOnly.test(clause)) continue;
      if (excludesAction.test(clause) || onlyCamera.test(clause.replace(/\bnot (?:just|only)\b/gi,""))) {
        required = false;
      } else if (subjectMovement.test(clause) || actorAction.test(clause) ||
                 actionCommand.test(clause) || actionRequest.test(clause)) required = true;
    }
  }
  return required;
}

// A new video can have a reference without being a request to animate saved slides.
export function wantsVideoDeliverable(request, {afterApproval = false} = {}) {
  request = visualRequestForTurn(request,afterApproval);
  if (/^\s*(?:please\s+)?(?:(?:can|could|would) you (?:explain|show|tell)(?: me)? )?(?:what|which|why|how|don.t|do not)\b/i.test(request) ||
      /^\s*(?:(?:can|could|would) you |please )*(?:plan|outline|research|suggest|recommend|describe|review|compare|explain|draft|write)\b/i.test(request) ||
      /\b(?:without|no|instead of) (?:any |a |the )?(?:videos?|mp4s?|clips?|gifs?)\b/i.test(request)) return false;
  return wantsSavedMotion(request) ||
    /\b(?:turn|convert)\b[^.!?\n]{1,80}\b(?:into|to|as)\s+(?:(?:an?|the|one) )?(?:videos?|mp4s?|gifs?|clips?|reels?)\b/i.test(request) ||
    /\b(?:make|render|create|generate|produce|export|give|send|deliver|record|want|need)\b(?:[\t ]+(?!(?:instructions?|plans?|scripts?|storyboards?|ideas?|options?|prompts?|captions?|frames?|stills?|images?|slides?|photos?|pictures?)\b)[\w-]+){0,9}[\t ]+\b(?:videos?|mp4s?|gifs?|clips?|reels?)\b(?!\s+(?:captions?|thumbnails?|covers?|scripts?|storyboards?|titles?|prompts?)\b)/i.test(request);
}

function inline(tokens) {
  return tokens.map(token => {
    if (token.type === "br") return "\n";
    if (token.type === "html") return /^<br\s*\/?\s*>$/i.test(token.raw) ? "\n" : "";
    const label = token.tokens ? inline(token.tokens) : token.text || "";
    if (token.type !== "link" && token.type !== "image") return label;
    const href = token.href;
    if (!/^https?:\/\//i.test(href)) return label;
    return label && label !== href ? label + " — " + href : href;
  }).join("");
}

function blocks(tokens, depth = 0) {
  const parts = [];
  let previous = "";
  for (const token of tokens) {
    if (["space", "hr", "def", "html"].includes(token.type)) continue;
    let text;
    if (token.type === "list") {
      text = token.items.map((item, index) => {
        const mark = token.ordered ? (token.start + index) + ". " : "• ";
        const check = item.task ? item.checked ? "☑ " : "☐ " : "";
        const body = blocks(item.tokens, depth + 1);
        return "  ".repeat(depth) + mark + check + body;
      }).join("\n");
    } else if (token.type === "table") {
      const cells = row => row.map(cell => inline(cell.tokens)).join(" · ");
      text = [cells(token.header), ...token.rows.map(cells)].join("\n");
    } else if (token.type === "blockquote") {
      text = "“" + blocks(token.tokens, depth).trim() + "”";
    } else if (token.type === "code") {
      text = token.text;
    } else {
      text = token.tokens ? inline(token.tokens) : token.text || "";
    }
    if (!text) continue;
    if (parts.length) parts.push(depth && (previous === "list" || token.type === "list") ? "\n" : "\n\n");
    parts.push(text);
    previous = token.type;
  }
  return parts.join("");
}

export function phoneText(text, channel, { source = false } = {}) {
  if (source) return text;
  return channel === "whatsapp" ? whatsappText(text) : blocks(marked.lexer(text));
}

// Runtime completion notes keep their identifiers in the desk. On the phone,
// show the outcome in plain language and retain any blocker the answer omitted.
export function phoneCompletion(text, state, currentFiles = []) {
  if (state === "success") {
    if (!currentFiles.length) return text;
    const appendix = /\n\nVerified deliverables\n\n((?:- `(?:workspace\/outputs|artifacts)\/[^\r\n`]+`(?:\n|$))+)$/.exec(text);
    if (!appendix) return text;
    const retained = appendix[1].trimEnd().split("\n").filter(line=>currentFiles.includes(line.slice(3,-1)));
    return text.slice(0,appendix.index) + (retained.length ? "\n\nVerified deliverables\n\n" + retained.join("\n") : "");
  }
  const cleaned = text.replace(/\n\nBlocked: A required prerequisite needs your input\. Review the blocked tool and resolve its access or control request\.$/i, "").trim();
  const heading = "\n\nStill unmet:\n";
  const start = cleaned.lastIndexOf(heading);
  if (start < 0) return cleaned || text;
  const tail = cleaned.slice(start + heading.length);
  if (!/^- [\w.-]+(?:: | \((?:unverified|blocked)\))/m.test(tail.split("\n")[0])) return cleaned;
  const answer = cleaned.slice(0, start).trim();
  const [outcomes, other] = tail.split(/\n\n(?=Blocked: |Changed requirements:)/, 2);
  if (/\b(?:not yet|hasn[’']t|haven[’']t|couldn[’']t|can[’']t|incomplete|unable|blocked)\b/i.test(answer) && !other)
    return answer;
  const notes = outcomes.split("\n").filter(line => line.startsWith("- ")).map(line =>
    line.replace(/^- [\w.-]+:\s*/, "").replace(/ \(blocked\): /, ". ").replace(/^- [\w.-]+ \((?:unverified|blocked)\)$/, ""),
  ).filter(Boolean);
  const pending = notes.length ? "Still pending\n" + notes.map(note => "• " + note).join("\n") : "I couldn’t verify that everything was completed.";
  return [answer, pending, other?.replace(/^Blocked: /, "")].filter(Boolean).join("\n\n");
}

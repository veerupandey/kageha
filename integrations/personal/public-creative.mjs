import { editedSlidePositions, hasVisualQualityFeedback } from "./phone-text.mjs";

const carousel = /\b(?:carousels?|slides?)\b/i;
export const closedCreativeBrowserReply = "That browser step is closed. Your carousel stays in this conversation.";
const creation = /\b(?:create|make|draft|design|prepare|build|revise|assemble|produce|update|redesign|generate)\b/i;
const ownerBrowserAction = /\b(?:browser[_ ](?:script|close|click|fill|open|navigate)|(?:run|execute|inject)\b[^.!?\n]{0,40}\b(?:scripts?|javascript)|use\s+(?:js|javascript)\b|(?:open|use|launch)\b[^.!?\n]{0,24}\bbrowsers?|(?:close|shut|dismiss)\b[^.!?\n]{0,40}\b(?:tabs?|browsers?|pages?))\b/i;
const ownerPublishing = /(?:^|[.!?;\n]\s*|\b(?:then|and|please|to)\s+)(?:now\s+)?(?:post|publish|schedule|submit|upload)\s+(?:(?:(?:a|the|this|that|my|our|new|final)\s+)*(?:it|them|carousels?|slides?|drafts?|images?|posts?)|(?:to|on)\s+instagram)\b/i;
const rejectedSource = /\b(?:(?:do not|don['’]t|never)\s+(?:open|read|visit|use|fetch|browse)|(?:avoid|skip)(?:\s+(?:opening|reading|visiting|using|fetching|browsing))?)\s+(?:(?:the|this|our|any|a|public)\s+)*[<(]?(\S+)/gi;
const genericSource = /^(?:web(?:site)?|site|internet|sources?)\b/i;
// Accept apex DNS names and their explicit www hosts. Do not reinterpret a
// longer host, an IP literal, or a rewritten authority as that public origin.
const storefrontAddress = /^https:\/\/((?:www\.)?[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.([a-z]{2,63}))(?=\/|$)(.*)$/i;
const privateSuffix = /^(?:arpa|corp|example|home|internal|intranet|invalid|lan|local|localhost|localdomain|onion|private|test)$/i;
const reservedHost = /^(?:www\.)?example\.(?:com|net|org)$/i;
const publicPath = /^\/(?:products\/[a-z0-9]+(?:-[a-z0-9]+)*|(?:pages\/)?brewing-guide)\/?$/;
const sourceToken = /(?:^|[\s(<])((?:https:\/\/|[a-z0-9-]+\.)[^\s<>"`]*)/gi;
const sourceWording = /\b(?:at|from|read|see|site|source|use|using|visit|website|with):?\s*[<(]?\s*$/i;
const productSourceDirection = /\b(?:use|read|find|fetch|check|cite|retrieve|consult|verify against)\b[^.!?\n]{0,160}\b(?:official site|storefront|website|product (?:page|source|photo)|(?:tin|packaging) photo|brewing guide)\b/i;
const standaloneSource = /^(?:[-*]\s*)?$/;
const priorVisual = /\b(?:(?:this|that|these|those|the same|the existing)\s+(?:saved\s+)?(?:carousels?|slides?|images?|visuals?)|(?:carousels?|slides?|images?|visuals?)\s+(?:you|we)\s+(?:(?:have|just)\s+){0,2}(?:create[ds]?|made|prepared|built|designed|generated))\b/i;
const revisionCommand = /\b(?:redo|remake|rework|regenerate|revise|update|redesign|refresh)\s+(?:the\s+)?(?:carousels?|slides?|images?|visuals?)\b/i;
const revisionVerb = /\b(?:create|make|design|redesign|render|generate|build|revise|update|change|redo|remake|rework|regenerate|refresh)\b/i;
const competingSource = /(?:\b[a-z][a-z0-9+.-]*:\/\/|\bwww\.|(?:[\p{L}\p{N}][\p{L}\p{N}-]*\.)+\p{L}{2,}\b|\b(?:\d{1,3}\.){3}\d{1,3}\b|#instagram=)/iu;

function publicStorefrontUrl(text) {
  if (typeof text !== "string" || text.length > 2048 || /\s/.test(text)) return null;
  const match = storefrontAddress.exec(text);
  if (!match) return null;
  const [, hostname, suffix, path] = match;
  if (privateSuffix.test(suffix) || reservedHost.test(hostname)) return null;
  if (path !== "" && path !== "/" && !publicPath.test(path)) return null;
  return new URL(text);
}

const asHttps = token => /^https:\/\//i.test(token) ? token : "https://" + token;
const trimPunctuation = token => token.replace(/[),.;!]$/, "");

function ownerLines(text) {
  if (typeof text !== "string") return [];
  const lines = [];
  let fence;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line.startsWith(">")) continue;
    const marker = /^(?:`{3,}|~{3,})/.exec(line)?.[0];
    if (marker) {
      if (!fence) fence = marker;
      else if (line === marker && marker[0] === fence[0] && marker.length >= fence.length) fence = null;
    } else if (!fence) {
      lines.push(line);
    }
  }
  return lines;
}

function rejectsSources(wording) {
  return [...wording.matchAll(rejectedSource)].some(([, token]) =>
    genericSource.test(token) || competingSource.test(token));
}

function explicitActionBoundary(wording) {
  return ownerBrowserAction.test(wording) || ownerPublishing.test(wording) || rejectsSources(wording);
}

export function publicCreativeSourceBoundary(text) {
  const wording = ownerLines(text).join("\n");
  return competingSource.test(wording) || explicitActionBoundary(wording);
}

export function publicCreativeRevision(text) {
  if (typeof text !== "string" || !text.trim() || /^\s*(?:>|```|~~~)/m.test(text) ||
      competingSource.test(text) || explicitActionBoundary(text)) return false;
  if (revisionCommand.test(text) || hasVisualQualityFeedback(text) || editedSlidePositions(text) !== null) return true;
  const reference = priorVisual.exec(text);
  if (!reference) return false;
  const instruction = text.slice(0, reference.index) + " " + text.slice(reference.index + reference[0].length);
  return revisionVerb.test(instruction);
}

export function publicCreativeReadSource(text) {
  return publicStorefrontUrl(text)?.href ?? null;
}

export function publicCreativeSources(text, {allowProductSource = false} = {}) {
  const owner = ownerLines(text);
  const wording = owner.join("\n");
  if (explicitActionBoundary(wording) ||
      !(carousel.test(wording) && creation.test(wording) || allowProductSource && productSourceDirection.test(wording))) return [];

  const sources = new Set();
  for (const line of owner) {
    for (const match of line.matchAll(sourceToken)) {
      const token = match[1];
      const candidate = asHttps(token);
      const url = publicStorefrontUrl(candidate) ?? publicStorefrontUrl(trimPunctuation(candidate));
      if (!url) continue;
      const before = line.slice(0, match.index);
      const after = line.slice(match.index + match[0].length);
      const standalone = standaloneSource.test(before) && /^[>)]?$/.test(after);
      if (candidate === token || /^(?:www\.)?kageha\.ca$/.test(url.hostname) ||
          standalone || sourceWording.test(before)) sources.add(url.href);
    }
  }
  return [...sources];
}

// True only when the gateway may decline this proposed action and continue
// using public read-only evidence. This never authorizes a script or tab close.
export function publicCreativeBrowserApproval(taskText, decision, sources) {
  const detail = decision?.detail;
  if (!Array.isArray(sources) || !sources.length || typeof detail !== "string" || /[\r\n]/.test(detail) ||
      explicitActionBoundary(ownerLines(taskText).join("\n"))) return false;
  let match;
  if (decision.action === "browser_script") match = /^Run browser script on (\S+)$/.exec(detail);
  if (decision.action === "browser_close")
    match = /^Close the browser tab '[^\r\n]{1,240}' at (\S+)\? Unsaved entries may be lost\.$/.exec(detail);
  const target = match && publicStorefrontUrl(match[1]);
  if (!target) return false;
  // If a future decision includes the full destination, check it instead of
  // trusting the native detail, which removes query strings before display.
  if (decision.url != null && publicStorefrontUrl(decision.url)?.href !== target.href) return false;
  return sources.some(value => {
    const source = publicStorefrontUrl(value);
    return source && (source.href === target.href ||
      (source.origin === target.origin && source.pathname === "/" && target.pathname.startsWith("/products/")));
  });
}

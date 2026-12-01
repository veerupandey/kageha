import { createHash } from "node:crypto";

export function captionArtifactRef(caption) {
  const link = typeof caption === "string" && /^\[([^\[\]\r\n]+)\]\(<?((?:artifacts|workspace\/outputs)\/[^\s)>]+)>?\)$/.exec(caption.trim());
  if (!link) return null;
  let ref;
  try { ref = decodeURIComponent(link[2]); } catch { return null; }
  const parts = ref.split("/");
  if (ref.length > 2048 || !/\.(?:md|mdown|markdown|txt)$/i.test(ref) || /[\\\x00-\x1f]/.test(ref) ||
      parts.some(part=>!part || part.startsWith(".")) ||
      !/\bcaption\b/i.test(link[1]) && !/(?:^|[^a-z0-9])caption(?:[^a-z0-9]|$)/i.test(parts.at(-1))) return null;
  return ref;
}

export function captionArtifactText(file) {
  if (!file || file.error || !["text/markdown","text/plain"].includes(file.mime) ||
      !file.bytes?.length || file.bytes.length > 16 * 1024) return null;
  let text;
  try { text = new TextDecoder("utf-8",{fatal:true}).decode(file.bytes); } catch { return null; }
  text = text.replace(/\r\n?/g,"\n").trim();
  const section = /^(?:#{1,6}[ \t]+(?:(?:instagram|final)[ \t]+)?caption:?[ \t]*|(?:(?:instagram|final)[ \t]+)?caption:[ \t]*)\n+/i.exec(text);
  if (section) text = text.slice(section[0].length).split(/\n {0,3}#{1,6}[ \t]+\S/,1)[0].trim();
  if (!text || /[\x00-\x08\x0b-\x1f\x7f]/.test(text) || captionArtifactRef(text) ||
      /^(?:artifacts|workspace\/outputs)\/\S+$/.test(text) || [...text].length > 2200) return null;
  return text;
}

export function frozenCaptionArtifactText(file) {
  const text = captionArtifactText(file);
  return text && createHash("sha256").update(file.bytes).digest("hex") === file.hash ? text : null;
}

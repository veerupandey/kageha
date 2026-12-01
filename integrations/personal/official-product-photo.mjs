import sharp from "sharp";
import { mediaLimit } from "./message-media.mjs";

const visualWork = /\b(?:images?|photos?|photographs?|pictures?|videos?|clips?|reels?|slides?|slideshows?|decks?|presentations?|posters?|carousels?|thumbnails?)\b/i;
const photoRequest = /\b(?:do you have|(?:(?:can|could|would|will) you (?:please )?|please )(?:send|provide|upload|attach|share|give))\b/i;
const exactPhoto = /\b(?:original|official|exact|real|actual|authentic)\b[^.!?\n]{0,100}\b(?:photo|photograph|picture|image)\b/i;
const ownerSourceOnly = /\b(?:(?:do not|don['’]t|never) (?:use|fetch|download|source)[^.!?\n]{0,60}\b(?:site|website|web|internet|online|public)|use only (?:(?:my|our)(?: (?:supplied|attached|uploaded|provided))?|the (?:supplied|attached|uploaded|provided)) (?:photo|picture|image|file))\b/i;
const imageTypes = {
  "image/jpeg": { format: "jpeg", extension: "jpg" },
  "image/png": { format: "png", extension: "png" },
  "image/webp": { format: "webp", extension: "webp" },
};

function publicHttps(value) {
  if (typeof value !== "string") return null;
  try {
    const url = new URL(value);
    if (url.protocol === "https:" && !url.username && !url.password && !url.port && !url.hash &&
        /^(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z](?:[a-z0-9-]*[a-z0-9])?$/i.test(url.hostname) &&
        !/\.(?:localhost|local|internal)$/i.test(url.hostname)) return url;
  } catch {
    return null;
  }
  return null;
}

function catalogUrls(entry) {
  const product = publicHttps(entry?.productUrl);
  const image = publicHttps(entry?.imageUrl);
  return product && image && product.origin === image.origin ? { product, image } : null;
}

function words(value) {
  return value.normalize("NFKD").toLowerCase().replace(/\p{Mark}/gu, "")
    .replace(/[^\p{L}\p{N}]+/gu, " ").trim();
}

function includesPhrase(text, phrase) {
  const phraseWords = typeof phrase === "string" && words(phrase);
  return !!phraseWords && ` ${text} `.includes(` ${phraseWords} `);
}

export function canReuseOfficialProductPhoto(workText, title) {
  const ownerText = workText.split("\n").filter(line=>!/^\s*>/.test(line)).join("\n");
  return visualWork.test(ownerText) && !ownerSourceOnly.test(ownerText) && includesPhrase(words(ownerText),title);
}

export function matchOfficialProductPhoto({ catalog, question, workText }) {
  if (!Array.isArray(catalog) || typeof question !== "string" || typeof workText !== "string" ||
      !visualWork.test(workText) || ownerSourceOnly.test(workText)) return null;
  const request = photoRequest.exec(question);
  if (!request) return null;
  const requestText = question.slice(request.index)
    .split(/[!?\n]|\.(?:\s|$)|\b(?:so (?:I|we) can|alongside|to use with)\b/i, 1)[0];
  if (!exactPhoto.test(requestText)) return null;
  const requestWords = words(requestText);
  const workWords = words(workText);
  const domains = /(?:[a-z0-9][a-z0-9-]*\.)+[a-z][a-z0-9-]*/gi;
  const workDomains = (workText.match(domains) ?? []).map(domain => domain.toLowerCase());
  const brandWords = words(workText.replace(domains, " "));
  const matches = catalog.filter(entry => {
    const urls = catalogUrls(entry);
    if (!urls || typeof entry.brand !== "string" || !words(entry.brand) ||
        typeof entry.product !== "string" || !words(entry.product) ||
        (!workDomains.includes(urls.product.hostname) && !includesPhrase(brandWords, entry.brand))) return false;
    const names = [entry.product, ...(Array.isArray(entry.aliases) ? entry.aliases : [])];
    return names.some(name => includesPhrase(requestWords, name)) &&
      names.some(name => includesPhrase(workWords, name));
  });
  return matches.length === 1 ? matches[0] : null;
}

async function readImage(body) {
  const reader = body.getReader();
  let size = 0;
  const chunks = [];
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return Buffer.concat(chunks, size);
      size += value.byteLength;
      if (size > mediaLimit) {
        void reader.cancel().catch(() => {});
        return null;
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
}

export async function fetchOfficialProductPhoto(entry, { fetchImpl = globalThis.fetch } = {}) {
  const urls = catalogUrls(entry);
  if (!urls) return null;
  try {
    const response = await fetchImpl(urls.image.href, {
      headers: {
        accept: Object.keys(imageTypes).join(", "),
        referer: urls.product.origin + "/",
        "user-agent": "KagehaPersonal/1.0",
      },
      redirect: "error",
      signal: AbortSignal.timeout(6000),
    });
    const mime = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
    const type = Object.hasOwn(imageTypes, mime) ? imageTypes[mime] : null;
    const length = response.headers.get("content-length");
    if (response.status !== 200 || response.redirected ||
        (response.url && response.url !== urls.image.href) || !type || !response.body ||
        (length !== null && (!/^\d+$/.test(length) || Number(length) < 1 || Number(length) > mediaLimit))) {
      void response.body?.cancel().catch(() => {});
      return null;
    }
    const bytes = await readImage(response.body);
    if (!bytes?.length) return null;
    // Detect the actual format and dimensions before registering the original bytes.
    const metadata = await sharp(bytes, { limitInputPixels: 24_000_000, failOn: "warning" }).metadata();
    if (metadata.format !== type.format || !metadata.width || !metadata.height ||
        metadata.width * metadata.height > 24_000_000 || (metadata.pages ?? 1) !== 1) return null;
    const name = typeof entry.filename === "string" && entry.filename.length <= 128 &&
      /^[a-z0-9][a-z0-9._-]*$/i.test(entry.filename) ? entry.filename : "official-product-photo";
    const filename = name.replace(/\.(?:jpe?g|png|webp)$/i, "") + "." + type.extension;
    return { blob: new Blob([bytes], { type: mime }), filename, sourceUrl: urls.image.href };
  } catch {
    return null;
  }
}

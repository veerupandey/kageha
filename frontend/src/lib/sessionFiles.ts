export function safeRelativeSessionPath(value: string): string | undefined {
  const path = value.replace(/^(\.\/)+/, "");
  if (!path || /^(?:[a-z][a-z\d+.-]*:|[/?#])/i.test(path) || /\.\.|\\|\p{Cc}/u.test(path)) {
    return undefined;
  }
  return path;
}

export function sessionFilesPrefix(sessionId: string): string {
  return `/api/sessions/${encodeURIComponent(sessionId)}/files/`;
}

export function sessionFileUrl(sessionId: string, path: string): string {
  return sessionFilesPrefix(sessionId) + path.split("/").map(encodeURIComponent).join("/");
}

export function resolveSessionAssetUrl(rawPath: string, sessionId: string): string | null {
  const trimmed = rawPath.trim();
  const prefix = sessionFilesPrefix(sessionId);
  if (trimmed.startsWith(prefix)) {
    try {
      const rel = safeRelativeSessionPath(decodeURIComponent(trimmed.slice(prefix.length)));
      return rel ? sessionFileUrl(sessionId, rel) : null;
    } catch {
      return null;
    }
  }
  const rel = safeRelativeSessionPath(trimmed);
  return rel ? sessionFileUrl(sessionId, rel) : null;
}

export function sanitizeFilename(name: string | undefined, fallback: string): string {
  return (name || fallback).replace(/[^a-zA-Z0-9_-]+/g, "-");
}

export function downloadBlob(content: BlobPart, mimeType: string, filename: string): void {
  const url = URL.createObjectURL(new Blob([content], { type: mimeType }));
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export type MediaKind = "image" | "video" | "audio" | "archive" | "code" | null;

export function classifyMediaKind(pathOrName: string, mime = ""): MediaKind {
  const lowerMime = mime.toLowerCase();
  const ext = pathOrName.split(".").pop()?.toLowerCase() ?? "";
  if (lowerMime.startsWith("image/") || /^(png|jpe?g|gif|webp|svg|avif)$/.test(ext)) return "image";
  if (lowerMime.startsWith("video/") || /^(mp4|webm|mov|m4v)$/.test(ext)) return "video";
  if (lowerMime.startsWith("audio/") || /^(mp3|wav|ogg|m4a|flac|aac)$/.test(ext)) return "audio";
  if (/^(zip|tar|gz|tgz|7z|rar)$/.test(ext)) return "archive";
  if (/^(tsx?|jsx?|rs|py|json|ya?ml|toml|sh|css|html|csv)$/.test(ext)) return "code";
  return null;
}

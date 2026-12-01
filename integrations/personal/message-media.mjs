// Common attachment envelope used by phone transports and assistant clients.
export const mediaLimit = 16 * 1024 * 1024;
export const mediaBodyLimit = Math.ceil(mediaLimit / 3) * 4 + 128 * 1024;
const mediaError = (message, status = 400) => Object.assign(Error(message), { status });

export function decodeFiles(files = []) {
  if (!Array.isArray(files) || files.length > 8) throw mediaError("Expected up to eight attachments");
  let remaining = mediaLimit;
  return files.map((f) => {
    if (!f || typeof f.name !== "string" || !f.name || f.name.length > 240 ||
        /[/\\\x00-\x1f\x7f]/.test(f.name) || [".", ".."].includes(f.name) ||
        typeof f.mime !== "string" || !/^[a-z0-9.+-]+\/[a-z0-9.+-]+$/i.test(f.mime) ||
        typeof f.data !== "string" || !f.data.length)
      throw mediaError("Invalid attachment name, MIME type or data");
    if (f.data.length > 4 * Math.ceil(remaining / 3)) throw mediaError("Attachments exceed 16 MiB", 413);
    const bytes = Buffer.from(f.data, "base64");
    if (!bytes.length || bytes.toString("base64") !== f.data) throw mediaError("Invalid attachment base64");
    remaining -= bytes.length;
    if (remaining < 0) throw mediaError("Attachments exceed 16 MiB", 413);
    return { name: f.name, mime: f.mime, bytes };
  });
}

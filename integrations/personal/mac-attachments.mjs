import { open, realpath } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, join, sep } from "node:path";

export async function readMessageAttachments(items) {
  const files = [];
  const root = await realpath(join(homedir(), "Library", "Messages", "Attachments"))
    .catch(() => null);
  if (!root) return files;
  let remaining = 16 * 1024 * 1024;
  for (const item of (items || []).slice(0, 8)) {
    if (item.missing || typeof item.original_path !== "string") continue;
    const filename = item.original_path.replace(/^~\//, homedir() + "/");
    const actual = await realpath(filename).catch(() => "");
    if (!actual.startsWith(root + sep)) continue;
    const fd = await open(actual, "r").catch(() => null);
    if (!fd) continue;
    try {
      const info = await fd.stat();
      if (!info.isFile() || info.size < 1 || info.size > remaining) continue;
      const bytes = Buffer.alloc(info.size);
      const { bytesRead } = await fd.read(bytes, 0, info.size, 0);
      if (bytesRead !== info.size) continue;
      files.push({
        name: basename(item.transfer_name || item.filename || actual).slice(0, 240),
        mime: item.mime_type || "application/octet-stream",
        data: bytes.toString("base64"),
      });
      remaining -= info.size;
    } finally {
      await fd.close();
    }
  }
  return files;
}

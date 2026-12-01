/** Read bounded multipart JPEG parts without relying on browser MJPEG images. */
export async function* browserFrames(body: ReadableStream<Uint8Array>) {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = new Uint8Array(64 * 1024);
  let pos = 0;
  let used = 0;
  let length: number | null = null;
  const compact = () => {
    if (pos === 0) return;
    if (pos === used) {
      pos = 0;
      used = 0;
    } else if (pos >= buffer.length >>> 1) {
      buffer.copyWithin(0, pos, used);
      used -= pos;
      pos = 0;
    }
  };
  const append = (chunk: Uint8Array) => {
    compact();
    const available = used - pos;
    if (used + chunk.length > buffer.length) {
      if (pos > 0 && available + chunk.length <= buffer.length) {
        buffer.copyWithin(0, pos, used);
        used = available;
        pos = 0;
      } else {
        const nextSize = Math.max(buffer.length * 2, available + chunk.length);
        const grown = new Uint8Array(nextSize);
        if (available > 0) grown.set(buffer.subarray(pos, used), 0);
        buffer = grown;
        used = available;
        pos = 0;
      }
    }
    buffer.set(chunk, used);
    used += chunk.length;
  };
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) throw new Error("Browser preview connection ended");
      append(value);
      while (true) {
        if (length === null) {
          let end = -1;
          for (let i = pos; i + 3 < used; i++) {
            if (buffer[i] === 13 && buffer[i + 1] === 10 && buffer[i + 2] === 13 && buffer[i + 3] === 10) {
              end = i;
              break;
            }
          }
          if (end < 0) {
            if (used - pos > 8192) throw new Error("Invalid browser preview headers");
            break;
          }
          const header = decoder.decode(buffer.subarray(pos, end));
          const match = /(?:^|\r\n)Content-Length:\s*(\d+)\s*(?:\r\n|$)/i.exec(header);
          length = match ? Number(match[1]) : 0;
          if (length < 1 || length > 16 * 1024 * 1024) throw new Error("Invalid browser preview frame length");
          pos = end + 4;
        }
        if (used - pos < length) break;
        const frame = buffer.slice(pos, pos + length);
        pos += length;
        length = null;
        compact();
        yield frame;
      }
    }
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

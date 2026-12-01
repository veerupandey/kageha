import { execFile } from "node:child_process";
import sharp from "sharp";

const maxBytes = 8 * 1024 * 1024;
const maxPixels = 16_000_000;
const maxLines = 80;
const maxLineLength = 160;
const maxConcurrent = 2;
let active = 0;

// Use the system Vision framework. The image travels only over the child pipe.
const recognize = `
ObjC.import('Foundation');
ObjC.import('Vision');
const image = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
const request = $.VNRecognizeTextRequest.alloc.init;
request.recognitionLevel = 1;
request.usesLanguageCorrection = true;
const handler = $.VNImageRequestHandler.alloc.initWithDataOptions(image, $({}));
if (!handler.performRequestsError($([request]), Ref())) throw new Error('Image text unavailable');
const results = request.results;
const lines = [];
for (let i = 0; i < Math.min(results.count, ${maxLines}); i++) {
  const candidate = results.objectAtIndex(i).topCandidates(1).firstObject;
  if (candidate) lines.push(ObjC.unwrap(candidate.string).slice(0, ${maxLineLength}));
}
JSON.stringify(lines);
`;

function recognizeWithVision(bytes) {
  return new Promise((resolve, reject) => {
    // Vision and its scripting host can take a few seconds to initialize on a busy Mac.
    const child = execFile("/usr/bin/osascript", ["-l", "JavaScript", "-e", recognize],
      {timeout: 6_000, killSignal: "SIGKILL", maxBuffer: 48 * 1024}, (error, output) => {
        if (error) reject(error);
        else resolve(output);
      });
    child.stdin.on("error", () => {});
    child.stdin.end(bytes);
  });
}

export async function imageText(bytes) {
  if (process.platform !== "darwin" || !Buffer.isBuffer(bytes) || !bytes.length ||
      bytes.length > maxBytes || active >= maxConcurrent) return [];
  active += 1;
  try {
    const image = sharp(bytes, {limitInputPixels: maxPixels});
    const metadata = await image.metadata();
    const width = metadata.autoOrient?.width ?? metadata.width;
    const enlarge = width < 900;
    // Small text in forwarded screenshots is easier to read at twice the width.
    const input = await image.autoOrient().resize({width: enlarge ? width * 2 : 1_800,
      height: 2_800, fit: "inside", withoutEnlargement: !enlarge}).png().timeout({seconds: 2}).toBuffer();
    const lines = JSON.parse(await recognizeWithVision(input));
    return Array.isArray(lines) && lines.length <= maxLines &&
      lines.every(line => typeof line === "string" && line.length <= maxLineLength) ? lines : [];
  } catch {
    return [];
  } finally {
    active -= 1;
  }
}

import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

const exec = promisify(execFile);
const checkTimeout = 20_000;
const timelineLimit = 4 * 1024 * 1024;
const motionSide = 48;
const frameBytes = motionSide * motionSide * 3;
const significantPixels = Math.ceil(motionSide * motionSide * 0.007);
const significantChannelChange = 12;
const subjectSide = 64;
const subjectBorder = 11;
const subjectEnd = subjectSide - subjectBorder;
const subjectFrameBytes = subjectSide * subjectSide;
const subjectSampleRate = 8;
const subjectDelta = 19;
const formats = new Map([
  ["video/mp4", "mov"], ["video/quicktime", "mov"], ["video/x-m4v", "mov"],
  ["video/3gpp", "mov"], ["video/3gpp2", "mov"], ["video/webm", "matroska"],
  ["video/x-matroska", "matroska"], ["video/x-msvideo", "avi"], ["video/mpeg", "mpeg"],
  ["video/ogg", "ogg"], ["image/gif", "gif"],
]);

export const videoDemuxer = mime => formats.get(mime);

function output(map, sampleFrames) {
  // Preserve variable-frame timing instead of rounding to the average frame rate.
  return ["-map", map, "-an", "-sn", "-dn", "-threads", "1", "-fps_mode", "passthrough",
    "-enc_time_base", "1/1000000",
    ...(sampleFrames ? ["-frames:v", String(sampleFrames)] : [])];
}

function visibleChange(reference, frame) {
  let changed = 0;
  for (let i = 0; i < frame.length; i += 3) {
    if (Math.max(Math.abs(frame[i] - reference[i]), Math.abs(frame[i + 1] - reference[i + 1]),
      Math.abs(frame[i + 2] - reference[i + 2])) >= significantChannelChange && ++changed >= significantPixels) return true;
  }
  return false;
}

async function readPixels(stream) {
  const frame = Buffer.allocUnsafe(frameBytes);
  const previous = Buffer.allocUnsafe(frameBytes);
  let reference, cursor = 0, bytes = 0;
  let repeatedReference = false, previousChange = false, sustainedChange = false, transitions = 0;
  for await (const chunk of stream) {
    bytes += chunk.length;
    for (let start = 0; start < chunk.length && !sustainedChange;) {
      const copied = chunk.copy(frame, cursor, start, start + frameBytes - cursor);
      cursor += copied;
      start += copied;
      if (cursor !== frameBytes) continue;
      if (!reference) reference = Buffer.from(frame);
      else {
        // Compare with the initial frame so small changes can accumulate over time.
        const changed = visibleChange(reference, frame);
        const moved = visibleChange(previous, frame);
        if (moved) transitions++;
        if (!changed) repeatedReference = true;
        // A repeated baseline and two changed frames distinguish a brief move from
        // a flash. Multiple distinct transitions can also establish continuous motion.
        sustainedChange = transitions >= 3 || (previousChange && changed && (repeatedReference || moved));
        previousChange = changed;
      }
      frame.copy(previous);
      cursor = 0;
    }
  }
  return {frames:bytes / frameBytes, sustainedChange, previousChange};
}

function interpolatedPixel(frame, x, y) {
  const left = Math.floor(x), top = Math.floor(y);
  const index = top * subjectSide + left;
  const u = x - left, v = y - top;
  return (frame[index] * (1 - u) + frame[index+1] * u) * (1 - v) +
    (frame[index+subjectSide] * (1 - u) + frame[index+subjectSide+1] * u) * v;
}

function cameraTransform(before, after, anchors) {
  // Robust registration clips the loss from a moving object so that stationary
  // detail elsewhere in the image can still determine the camera transform.
  let best;
  function tryTransform(scale, dx, dy) {
    const xOffset = (1-scale) * (subjectSide-1)/2 + dx;
    const yOffset = (1-scale) * (subjectSide-1)/2 + dy;
    let error = 0;
    for (const {x,y,index} of anchors) {
      error += Math.min(24,Math.abs(after[index]-interpolatedPixel(before,scale*x+xOffset,scale*y+yOffset)));
    }
    error += 0.05 * (Math.abs(dx) + Math.abs(dy) + 10*Math.abs(scale-1));
    if (!best || error < best.error) best = {scale,dx,dy,xOffset,yOffset,error};
  }
  for (const scale of [0.90,0.95,1,1.05,1.10]) {
    for (let dx=-6; dx<=6; dx+=2) {
      for (let dy=-6; dy<=6; dy+=2) tryTransform(scale,dx,dy);
    }
  }
  for (const [translation,zoom] of [[1,0.025],[0.25,0.008]]) {
    const center = best;
    for (const stepScale of [-zoom,0,zoom]) {
      for (const stepX of [-translation,0,translation]) {
        for (const stepY of [-translation,0,translation]) tryTransform(center.scale+stepScale,center.dx+stepX,center.dy+stepY);
      }
    }
  }
  return best;
}

function localDifference(before, after) {
  if (before.equals(after)) return false;
  const anchors = [];
  const regions = new Set();
  const half = subjectSide / 2;
  for (let y=subjectBorder; y<subjectEnd; y+=3) {
    for (let x=subjectBorder; x<subjectEnd; x+=3) {
      const index = y * subjectSide + x;
      const contrast = Math.max(Math.abs(after[index-1]-after[index+1]),
        Math.abs(after[index-subjectSide]-after[index+subjectSide]));
      if (contrast < 15) continue;
      const region = Number(x >= half) + 2*Number(y >= half);
      anchors.push({x,y,index,region});
      regions.add(region);
    }
  }
  // A flat or single-object image cannot independently establish the camera.
  if (anchors.length < 18 || regions.size < 3) return false;
  const {scale,xOffset,yOffset} = cameraTransform(before, after, anchors);
  const stable = new Set();
  let stableCount = 0;
  for (const {x,y,index,region} of anchors) {
    if (Math.abs(after[index]-interpolatedPixel(before,scale*x+xOffset,scale*y+yOffset)) < 9) {
      stable.add(region);
      stableCount++;
    }
  }
  if (stable.size < 3 || stableCount < Math.max(14,anchors.length*0.55)) return false;
  let lighter = 0, darker = 0;
  const tiles = new Uint16Array(16);
  const tileWidth = Math.ceil((subjectEnd-subjectBorder)/4);
  for (let y=subjectBorder; y<subjectEnd; y++) {
    for (let x=subjectBorder; x<subjectEnd; x++) {
      const sourceX = scale*x+xOffset, sourceY = scale*y+yOffset;
      const value = after[y*subjectSide+x];
      const delta = value - interpolatedPixel(before,sourceX,sourceY);
      if (Math.abs(delta) < subjectDelta) continue;
      // A subpixel residual at a contrast edge can come from thumbnail
      // resampling. Treat the nearby registered pixels as unchanged as well.
      const aboveLeft = interpolatedPixel(before,sourceX-0.65,sourceY-0.65);
      const aboveRight = interpolatedPixel(before,sourceX+0.65,sourceY-0.65);
      const belowLeft = interpolatedPixel(before,sourceX-0.65,sourceY+0.65);
      const belowRight = interpolatedPixel(before,sourceX+0.65,sourceY+0.65);
      if (delta > 0 && value-Math.max(aboveLeft,aboveRight,belowLeft,belowRight) >= subjectDelta) lighter++;
      else if (delta < 0 && Math.min(aboveLeft,aboveRight,belowLeft,belowRight)-value >= subjectDelta) darker++;
      else continue;
      tiles[4*Math.floor((y-subjectBorder)/tileWidth)+Math.floor((x-subjectBorder)/tileWidth)]++;
    }
  }
  const changed = lighter + darker;
  if (changed < 18 || changed > (subjectEnd-subjectBorder)**2 * 0.30 ||
      Math.min(lighter,darker) < Math.max(5,changed*0.17)) return false;
  // A moving object leaves disappearing and appearing edges in the same part
  // of the image. Residual camera/encoding edges tend to span the scene.
  for (let row=0; row<3; row++) {
    for (let column=0; column<3; column++) {
      const index = 4*row+column;
      if (tiles[index]+tiles[index+1]+tiles[index+4]+tiles[index+5] >= 0.70*changed) return true;
    }
  }
  return false;
}

async function readSubjectPixels(stream) {
  const frame = Buffer.allocUnsafe(subjectFrameBytes);
  const previous = Buffer.allocUnsafe(subjectFrameBytes);
  const twoBack = Buffer.allocUnsafe(subjectFrameBytes);
  let cursor = 0, frames = 0, consecutive = 0, sustainedChange = false;
  for await (const chunk of stream) {
    for (let start=0; start<chunk.length;) {
      const copied = chunk.copy(frame,cursor,start,start+subjectFrameBytes-cursor);
      cursor += copied;
      start += copied;
      if (cursor !== subjectFrameBytes) continue;
      if (frames && !sustainedChange) {
        if (!localDifference(previous,frame)) consecutive = 0;
        // A flash can alternate two appearances in one region. Also require
        // that the visible structure progresses beyond the two-frame cycle.
        else if (consecutive && localDifference(twoBack,frame)) consecutive++;
        else consecutive = 1;
        sustainedChange = consecutive >= 3;
      }
      if (frames) previous.copy(twoBack);
      frame.copy(previous);
      frames++;
      cursor = 0;
    }
  }
  if (cursor) throw Error("Incomplete subject motion sample");
  return {frames,sustainedChange};
}

async function readTimeline(stream) {
  const chunks = [];
  let bytes = 0;
  for await (const chunk of stream) {
    bytes += chunk.length;
    if (bytes > timelineLimit) throw Error("Too many video frames to verify");
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString();
}

async function decodeMotion(input, sampleFrames, subject) {
  const filter = subject
    ? `[0:V:0]split=2[clock][subject];[clock]scale=${motionSide}:${motionSide}:flags=area,format=gray[timeline];` +
      `[subject]fps=${subjectSampleRate},scale=${subjectSide}:${subjectSide}:flags=area,format=gray[pixels]`
    : `[0:V:0]scale=${motionSide}:${motionSide}:flags=area,format=rgb24,split=2[timeline][pixels]`;
  const child = spawn("ffmpeg", [...input, "-filter_complex_threads", "1", "-filter_complex",
    filter,
    ...output("[timeline]", sampleFrames), "-f", "framecrc", "pipe:1",
    ...output("[pixels]", sampleFrames), "-f", "rawvideo", "pipe:3",
  ], {stdio:["ignore", "pipe", "ignore", "pipe"]});
  const timeout = setTimeout(() => child.kill("SIGKILL"), checkTimeout);
  try {
    const [[code], timeline, pixels] = await Promise.all([
      once(child, "close"), readTimeline(child.stdout),
      subject ? readSubjectPixels(child.stdio[3]) : readPixels(child.stdio[3]),
    ]);
    if (code !== 0) throw Error("Video decode did not finish");
    return {timeline, pixels};
  } finally {
    clearTimeout(timeout);
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
  }
}

export async function verifyVideoFiles(files, { requireMotion = false, requireSubjectMotion = false, seconds, sampleFrames } = {}) {
  for (const file of files) {
    if (file.error || !(file.mime?.startsWith("video/") || file.mime === "image/gif")) continue;
    if (requireSubjectMotion) {
      delete file.videoVerified;
      delete file.videoDuration;
      delete file.subjectMotionVerified;
    }
    const format = videoDemuxer(file.mime);
    let directory;
    try {
      if (!format || !file.bytes?.length) throw Error("Unsupported or empty video");
      directory = await mkdtemp(join(tmpdir(), "kageha-video-check-"));
      const input = join(directory, "input");
      await writeFile(input, file.bytes, { mode: 0o600 });
      const inputArgs = [
        "-nostdin", "-v", "error", "-xerror", "-max_alloc", "134217728", "-protocol_whitelist", "file",
        "-f", format, "-threads", "1", "-max_pixels", "33554432", "-i", input,
      ];
      const {timeline, pixels} = requireMotion || requireSubjectMotion ? await decodeMotion(inputArgs, sampleFrames, requireSubjectMotion) : {
        timeline:(await exec("ffmpeg", [...inputArgs, ...output("0:V:0", sampleFrames), "-filter_threads", "1",
          "-vf", "scale=64:64:flags=area,format=gray", "-f", "framecrc", "pipe:1",
        ], {timeout:checkTimeout, killSignal:"SIGKILL", maxBuffer:timelineLimit})).stdout,
      };
      const lines = timeline.split("\n");
      const frames = lines.filter(line => /^\d+,/.test(line)).map(line => line.split(","));
      if (frames.length < 2 || (pixels && !requireSubjectMotion && pixels.frames !== frames.length)) throw Error("Incomplete video sequence");
      const first = frames[0];
      const last = frames.at(-1);
      const timeBase = /^#tb 0: (\d+)\/(\d+)$/m.exec(timeline);
      const ticks = Number(last[2]) + Number(last[3]) - Number(first[2]);
      const tickSeconds = timeBase ? Number(timeBase[1]) / Number(timeBase[2]) : 0;
      const duration = ticks * tickSeconds;
      if (!Number.isFinite(duration) || duration <= 0) throw Error("No positive video duration");
      const heldTwoFrames = frames.length === 2 && pixels?.previousChange &&
        Math.min(Number(first[3]), Number(last[3])) * tickSeconds >= 0.12;
      if (requireSubjectMotion && !pixels.sustainedChange) {
        file.error = "has no verifiable subject movement beyond camera motion";
      } else if (pixels && !pixels.sustainedChange && !heldTwoFrames) {
        file.error = "has no visible frame changes";
      } else if (seconds && Math.abs(duration - seconds) > Math.max(0.25, seconds * 0.02)) {
        file.error = "runs for " + Number(duration.toFixed(2)) + " seconds instead of " + seconds;
      } else {
        file.videoVerified = true;
        file.videoDuration = duration;
        if (requireSubjectMotion) file.subjectMotionVerified = true;
      }
    } catch (error) {
      file.error = error.code === "ENOENT"
        ? "couldn’t be checked because video playback verification is unavailable"
        : "couldn’t be verified as a playable video";
    } finally {
      if (directory) await rm(directory, { recursive: true, force: true });
    }
  }
}

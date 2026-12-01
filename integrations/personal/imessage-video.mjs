import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, parse } from "node:path";
import { promisify } from "node:util";
import { verifyVideoFiles, videoDemuxer } from "./video-verification.mjs";

const exec = promisify(execFile);
export const inlineVideoLimit = 16 * 1024 * 1024;
export const inlineVideoMime = mime => ["video/mp4","video/quicktime","video/x-m4v"].includes(mime);
const common = ["-v","error","-max_alloc","134217728","-protocol_whitelist","file"];
const options = {timeout:25_000,killSignal:"SIGKILL",maxBuffer:256 * 1024};

function videoStreams(streams) {
  return streams.filter(s => s.codec_type === "video" && !s.disposition?.attached_pic);
}

async function streams(file, demuxer) {
  const {stdout} = await exec("ffprobe", [
    ...common,"-f",demuxer,"-show_entries","stream=codec_type,codec_name,pix_fmt,width,height:stream_disposition=attached_pic",
    "-of","json",file,
  ], options);
  return JSON.parse(stdout).streams || [];
}

async function prepare(file, checks, forceMp4) {
  const format = videoDemuxer(file.mime);
  if (!file.videoVerified || !file.mime?.startsWith("video/") || !format) return file;
  let directory, original = file;
  try {
    directory = await mkdtemp(join(tmpdir(),"kageha-imessage-video-"));
    const input = join(directory,"input");
    const output = join(directory,"output.mp4");
    await writeFile(input,file.bytes,{mode:0o600});
    const source = await streams(input,format);
    const [video] = videoStreams(source);
    const audio = source.filter(s => s.codec_type === "audio");
    const fits = inlineVideoMime(file.mime) && file.bytes.length <= inlineVideoLimit &&
      video?.codec_name === "h264" && video.pix_fmt === "yuv420p" && audio.every(s => s.codec_name === "aac");
    if (fits && (!forceMp4 || file.mime === "video/mp4")) return file;
    if (inlineVideoMime(file.mime) && !fits) original = {...file,deliveryLinkOnly:true};
    // Keep the original available if fitting an attachment would discard streams.
    if (!video || videoStreams(source).length !== 1 || source.some(s => s.codec_type === "subtitle")) {
      return original;
    }
    const {width,height} = video;
    const scale = Math.min(1,1920 / Math.max(width,height),1080 / Math.min(width,height));
    const bitrate = Math.min(8_000_000,Math.floor(inlineVideoLimit * 7 / file.videoDuration) - audio.length * 96_000);
    if (bitrate < 100_000) return original;
    const filters = "scale=iw*" + scale + ":ih*" + scale + ",scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p";
    await exec("ffmpeg", [
      "-nostdin",...common,"-xerror","-max_pixels","33554432","-threads","1","-f",format,"-i",input,
      "-map","0:V:0","-map","0:a?","-filter_threads","1","-vf",filters,"-fps_mode","passthrough",
      "-c:v","libx264","-preset","veryfast","-threads:v","2","-crf","21","-maxrate",String(bitrate),"-bufsize",String(bitrate),
      "-c:a","aac","-ac","2","-b:a","96k","-movflags","+faststart","-map_metadata","-1","-map_chapters","-1",
      "-fs",String(inlineVideoLimit+1),output,
    ], options);
    const size = (await stat(output)).size;
    if (!size || size > inlineVideoLimit) return original;
    const bytes = await readFile(output);
    const candidate = {...file,name:parse(file.name).name + ".mp4",mime:"video/mp4",bytes,
      hash:createHash("sha256").update(bytes).digest("hex"),videoVerified:false};
    const delivered = await streams(output,"mov");
    if (delivered.filter(s => s.codec_type === "audio").length === audio.length) {
      await verifyVideoFiles([candidate],{...checks,seconds:file.videoDuration});
      if (candidate.videoVerified) return candidate;
    }
  } catch {
    // The independently verified original remains available as a private file.
  } finally {
    if (directory) await rm(directory,{recursive:true,force:true});
  }
  return original;
}

export async function prepareIMessageVideos(files, checks, request) {
  const mp4 = /\bmp4s?\b/i.test(request);
  if (/\b(?:hevc|h\.?265|vp9|av1|prores|lossless)\b/i.test(request)) return;
  if (!mp4 && /\b(?:webm|mov|quicktime|m4v|matroska|mkv|avi|mpeg|og[gv]|3gpp?|gif)\b/i.test(request)) return;
  for (let index = 0; index < files.length; index++) files[index] = await prepare(files[index],checks,mp4);
}

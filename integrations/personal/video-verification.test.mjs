import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import test from "node:test";
import { verifyVideoFiles } from "./video-verification.mjs";

const tint = "color=c=0x666666:size=320x480:rate=12:duration=8";
const chroma = "nullsrc=s=320x480:r=12:d=8";

function render(name, source, filter, timing = []) {
  const bytes = execFileSync("ffmpeg", ["-nostdin", "-v", "error", "-f", "lavfi", "-i", source,
    ...(filter ? ["-vf", filter] : []), "-c:v", "mpeg4", "-q:v", "1", "-threads", "1", "-an",
    ...timing, "-movflags", "frag_keyframe+empty_moov", "-f", "mp4", "pipe:1"], {maxBuffer:8 * 1024 * 1024});
  return {name, mime:"video/mp4", bytes};
}

test("video motion ignores stills, encoder drift and isolated flashes while seeing color and brief movement", async t => {
  if (spawnSync("ffmpeg", ["-version"]).error?.code === "ENOENT") return t.skip("FFmpeg is unavailable");
  const negative = [
    render("still", tint),
    render("corner flash", tint, "drawbox=x=2:y=2:w=4:h=4:color=white:t=fill:enable='eq(n,48)'"),
    render("opening flash", tint, "drawbox=x=0:y=0:w=320:h=480:color=white:t=fill:enable='eq(n,0)'"),
    render("low amplitude noise", tint, "drawbox=x=0:y=0:w=320:h=480:color=0x6a6a6a:t=fill:enable='gte(n,48)'"),
  ];
  const positive = [
    render("continuous motion", "testsrc2=s=320x480:r=12:d=8"),
    render("brief movement", tint, "drawbox=x=40:y=36:w=60:h=72:color=white:t=fill:enable='between(n,48,49)'"),
    render("constant luma with chroma change", chroma, "geq=lum=128:cb='if(lt(N,48),80,176)':cr=128"),
    render("slow cumulative drift", chroma, "geq=lum='100+N/4':cb=128:cr=128"),
  ];
  await verifyVideoFiles([...negative,...positive], {requireMotion:true, seconds:8});
  for (const file of negative) assert.equal(file.error,"has no visible frame changes",file.name);
  for (const file of positive) assert.equal(file.videoVerified,true,file.name);
});

test("motion keeps duration and full-decode checks alongside a short reference sample", async t => {
  if (spawnSync("ffmpeg", ["-version"]).error?.code === "ENOENT") return t.skip("FFmpeg is unavailable");
  const moving = render("moving", "testsrc2=s=96x96:r=12:d=1");
  const tooShort = {...moving};
  const truncated = {...moving, bytes:moving.bytes.subarray(0, moving.bytes.length - 2500)};
  const still = render("reference still", "color=red:s=96x96:r=12:d=1");
  const terminalFlash = render("variable-frame terminal flash", tint,
    "drawbox=x=2:y=2:w=200:h=200:color=white:t=fill:enable='eq(n,95)',select='eq(n,0)+eq(n,95)'",
    ["-fps_mode", "vfr"]);
  const terminalFlashTimeline = {...terminalFlash};
  await verifyVideoFiles([tooShort], {requireMotion:true, seconds:2});
  await verifyVideoFiles([truncated], {requireMotion:true, seconds:1});
  await verifyVideoFiles([still], {sampleFrames:2});
  await verifyVideoFiles([terminalFlashTimeline], {seconds:8});
  await verifyVideoFiles([terminalFlash], {requireMotion:true, seconds:8});
  assert.equal(tooShort.error,"runs for 1 seconds instead of 2");
  assert.equal(truncated.videoVerified,undefined);
  assert.equal(truncated.error,"couldn’t be verified as a playable video");
  assert.equal(still.videoVerified,true);
  assert.equal(terminalFlashTimeline.videoVerified,true);
  assert.equal(terminalFlash.error,"has no visible frame changes");
});

test("subject motion separates sustained local movement from camera motion and flash", async t => {
  if (spawnSync("ffmpeg", ["-version"]).error?.code === "ENOENT") return t.skip("FFmpeg is unavailable");
  const frozenAt = rate => `testsrc2=s=320x480:r=${rate}:d=4,trim=end_frame=1,loop=loop=${rate*4-1}:size=1:start=0,setpts=N/(${rate}*TB)`;
  const frozen = frozenAt(12);
  const zoom = "zoompan=z='1+0.0013*on':x='iw/2-iw/zoom/2':y='ih/2-ih/zoom/2':d=1:s=320x480:fps=12";
  const pan = "crop=288:432:x='16+11*sin(PI*t)':y='22+12*cos(PI*t)'";
  const circle = frozen + "[plate];color=c=white:s=48x62:r=12:d=4," +
    "drawbox=x=4:y=3:w=32:h=26:c=black:t=fill[marker];[plate][marker]" +
    "overlay=x='138+52*cos(2*PI*t)':y='218+49*sin(2*PI*t)':shortest=1";
  const alternatingFlash = [0,1].flatMap(phase=>[110,162].map((x,index)=>
    `drawbox=x=${x}:y=167:w=50:h=88:color=${phase===index ? "white" : "black"}:t=fill:enable='eq(mod(n,2),${phase})'`)).join(",");
  const zoomOnly = render("camera zoom",frozen,zoom);
  const panOnly = render("camera pan",frozen,pan);
  const control = {...zoomOnly};
  const negative = [zoomOnly,panOnly,render("combined camera pan and zoom",frozen,pan+","+zoom),render("frozen scene",frozen),
    render("intermittent local flash",frozen,"drawbox=x=135:y=160:w=78:h=116:color=white:t=fill:enable='between(n,11,12)+between(n,34,35)'"),
    render("whole scene flash",frozen,"drawbox=x=0:y=0:w=320:h=480:color=white:t=fill:enable='eq(n,0)+eq(n,25)'"),
    render("alternating local flash",frozenAt(8),alternatingFlash),
  ];
  const positive = [render("circle against fixed scene",circle),render("circle during a gentle zoom",circle,zoom)];
  const tooShort = {...positive[0]};
  await verifyVideoFiles([...negative,...positive],{requireSubjectMotion:true,seconds:4});
  for (const file of negative) {
    assert.equal(file.error,"has no verifiable subject movement beyond camera motion",file.name);
    assert.equal(file.videoVerified,undefined,file.name);
  }
  for (const file of positive) {
    assert.equal(file.videoVerified,true,`${file.name}: ${file.error}`);
    assert.equal(file.subjectMotionVerified,true);
  }
  await verifyVideoFiles([control],{requireMotion:true,seconds:4});
  assert.equal(control.videoVerified,true);
  assert.equal(control.subjectMotionVerified,undefined);
  await verifyVideoFiles([control],{requireSubjectMotion:true,seconds:4});
  assert.equal(control.videoVerified,undefined);
  assert.equal(control.error,"has no verifiable subject movement beyond camera motion");
  await verifyVideoFiles([tooShort],{requireSubjectMotion:true,seconds:6});
  assert.equal(tooShort.error,"runs for 4 seconds instead of 6");
});

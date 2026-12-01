import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, receive, requestId } from "./assistant.mjs";
import { configureContinuity } from "./continuity.mjs";
import { advance, worker } from "./runtime.mjs";

const cfg = {hosted:{origin:"https://desk.example.test",token:"fixture-token"}};
const digest = bytes => createHash("sha256").update(bytes).digest("hex");

function render(format, video, audio) {
  return execFileSync("ffmpeg", [
    "-nostdin","-v","error","-f","lavfi","-i","testsrc2=s=96x160:r=20:d=1",
    "-f","lavfi","-i","sine=frequency=660:duration=1",
    "-c:v",video,"-threads:v","1","-c:a",audio,
    ...(format === "mp4" ? ["-movflags","frag_keyframe+empty_moov"] : []),
    "-f",format,"pipe:1",
  ]);
}

test("iMessage verifies a compatible moving result and resends frozen delivery bytes", async t => {
  if (["ffmpeg","ffprobe"].some(tool => spawnSync(tool,["-version"]).error?.code === "ENOENT")) {
    return t.skip("FFmpeg and FFprobe are unavailable");
  }
  const directory = mkdtempSync(join(tmpdir(),"kageha-test-imessage-video-"));
  const deliveredFile = join(directory,"delivery.mp4");
  t.after(() => rmSync(directory,{recursive:true,force:true}));
  const original = render("webm","libvpx-vp9","libopus");
  const compatible = render("mp4","libx264","aac");
  const incompatible = render("mp4","libvpx-vp9","libopus");
  for (const [title,ref,input,request,converted,inline] of [
    ["anonymous WebM","artifacts/tin.webm",original,"Make a 1-second video with obvious movement.",true,true],
    ["explicit MP4","artifacts/tin.webm",original,"Make a moving 1-second MP4 video.",true,true],
    ["requested WebM","artifacts/tin.webm",original,"Make a 1-second WebM video with obvious movement.",false,false],
    ["compatible H.264","artifacts/tin.mp4",compatible,"Make a moving 1-second MP4 video.",false,true],
    ["incompatible MP4 codecs","artifacts/tin.mp4",incompatible,"Make a moving 1-second MP4 video.",true,true],
  ]) await t.test(title, async () => {
    const db = journal(":memory:");
    try {
      initActions(db);
      configureContinuity(db,"imessage");
      const inbound = (id,text) => receive(db,{id:"linq:" + id,channel:"imessage",text});
      inbound("make",request);
      const task = db.prepare("UPDATE tasks SET session='clip-work',turn='render',state='working' WHERE request=? RETURNING *")
        .get(requestId("linq:make"));
      const api = async () => ({events:[{kind:"done",payload:{status:"success",message:"[Clip](" + ref + ")",turn_artifacts:[ref]}}],next_after:1});
      api.file = async () => input;
      await advance(db,task,api,assert.fail,cfg);
      assert.equal(db.prepare("SELECT state FROM tasks WHERE id=?").get(task.id).state,"success");
      const saved = db.prepare("SELECT f.id,f.name,f.mime,f.hash,b.bytes FROM result_files f JOIN result_bytes b USING(hash) WHERE task=?").get(task.id);
      assert.equal(saved.id,task.id + ":" + ref);
      assert.equal(saved.name,converted || ref.endsWith(".mp4") ? "tin.mp4" : "tin.webm");
      assert.equal(saved.mime,converted || ref.endsWith(".mp4") ? "video/mp4" : "video/webm");
      assert.equal(saved.hash,digest(saved.bytes));
      if (converted) {
        assert.notEqual(saved.hash,digest(input));
        writeFileSync(deliveredFile,saved.bytes);
        const info = JSON.parse(execFileSync("ffprobe", [
          "-v","error","-show_entries","stream=codec_name,width,height:format=duration","-of","json",deliveredFile,
        ]));
        assert.deepEqual(info.streams,[{codec_name:"h264",width:96,height:160},{codec_name:"aac"}]);
        assert.ok(Math.abs(Number(info.format.duration)-1) < 0.08);
      } else {
        assert.deepEqual(Buffer.from(saved.bytes),input);
      }
      const initial = "file:" + saved.id;
      assert.equal(!!db.prepare("SELECT file FROM result_delivery WHERE id=?").get(initial),inline);
      db.prepare("UPDATE outbox SET state='delivered',receipt='original-clip' WHERE id=?").run(initial);
      assert.match(inbound("repeat","Give me the final video"),/saved final video/);
      const tick = worker(db,assert.fail,assert.fail,cfg);
      tick();
      const state = db.prepare("SELECT state FROM result_requests WHERE id='linq:repeat'");
      for (let poll=0; poll<100 && state.get()?.state !== "done"; poll++) await delay(10);
      assert.equal(state.get()?.state,"done");
      const repeat = "resend:linq:repeat:" + ref;
      assert.ok(db.prepare("SELECT 1 FROM outbox WHERE id=?").get(repeat));
      assert.equal(db.prepare("SELECT file FROM result_delivery WHERE id=?").get(repeat)?.file,inline ? saved.id : undefined);
      assert.equal(db.prepare("SELECT count(*) total FROM tasks").get().total,1);
      assert.equal(db.prepare("SELECT count(*) total FROM result_bytes").get().total,1);
    } finally {
      db.close();
    }
  });
});

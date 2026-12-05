import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import { EventEmitter, once } from "node:events";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import twilio from "twilio";
import { initActions, action } from "./actions.mjs";
import { approvalQuestion, journal, receive, runDue, flushDigest, markOffered, messagePreview, notice } from "./assistant.mjs";
import { attachment,pageServer,queueResults } from "./results.mjs";
import { whatsappMedia } from "../channels/whatsapp.mjs";
import { carrier } from "./carrier.mjs";
import { createService } from "./server.mjs";
import { advance, backend, worker } from "./runtime.mjs";
import { configureContinuity } from "./continuity.mjs";
import { bindTopicSession } from "./topic-routing.mjs";
import { credentialFixture } from "../../crates/kageha-loop/tests/credential_fixture.mjs";
import { isolatedModelFixture } from "../../crates/kageha-loop/tests/isolated_model_fixture.mjs";
const cfg = {
  publicUrl: "https://assistant.example",
  sid: "AC" + "1".repeat(32),
  auth: "fixture",
  number: "+15550000000",
  ownerPhone: "+15550000001",
  wa: "whatsapp:+15550000000",
  macOwner: "owner@example.test",
  voicePin: "12345678",
  bridgeToken: "bridge-fixture",
  toolToken: "tool-fixture",
};
const pause = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 20000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const r = await fn();
    if (r) return r;
    await pause(100);
  }
  throw Error("Timed out");
}

test("owner task routing, exact decisions, scheduled follow-up and crash recovery", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-personal-"));
  try {
    const file = path.join(tmp, "delivery.db");
    let db = journal(file);
    initActions(db);
    const msg = (id, text) => receive(db, { id, channel: "sms", text });
    assert.equal(msg("1", "Find a dentist"), msg("1", "Find a dentist"));
    assert.match(msg("2", "Only after four"), /#1/);
    msg("3", "Find a restaurant");
    assert.match(msg("4", "Only after four"), /Which task/);
    msg("5", "send result via WhatsApp #1");
    db.prepare(
      "UPDATE tasks SET session='test',state='working' WHERE id=1",
    ).run();
    const t = db.prepare("SELECT * FROM tasks WHERE id=1").get();
    const call = {
      id: "a",
      session: "test",
      turn: createHash("sha256")
        .update("test:" + t.request)
        .digest("hex")
        .slice(0, 32),
      action: "personal_call",
      arguments: { phone: "+15550000002", message: "When are you open?" },
    };
    const receipt = action(db, cfg, call);
    assert.equal(action(db, cfg, call).id, receipt.id);
    assert.match(msg("6", "approve #2 " + receipt.id), /No matching/);
    msg("7", "approve #1 " + receipt.id);
    assert.equal(
      db.prepare("SELECT status FROM calls").get().status,
      "authorized",
    );
    const due = Date.now() + 60000;
    action(db, cfg, {
      ...call,
      id: "b",
      action: "personal_follow_up",
      arguments: {
        instruction: "Check the vendor reply",
        due: new Date(due).toISOString(),
      },
    });
    db.prepare("UPDATE outbox SET state='sending' WHERE id='task-ack:1'").run();
    db.close();
    db = journal(file);
    initActions(db);
    runDue(db, due);
    runDue(db, due);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM tasks").get().n, 3);
    assert.equal(
      db.prepare("SELECT state FROM outbox WHERE id='task-ack:1'").get().state,
      "uncertain",
    );
    assert.equal(
      db.prepare("SELECT channel FROM tasks WHERE id=1").get().channel,
      "whatsapp",
    );
    db.close();
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test("WhatsApp conversations use one bubble for a greeting, a check-in, or a quick answer", async () => {
  const db = journal(":memory:");
  initActions(db);
  try {
    const say = (id, text) => receive(db, { id, channel: "whatsapp", text });
    assert.equal(say("a", "hi"), "Hey 👋 What’s on your mind?");
    assert.equal(say("a", "hi"), "Hey 👋 What’s on your mind?");
    assert.equal(say("b", "There?"), "Yep, I’m here.");
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 0);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 2);
    const answer = "For **two** cups, use `**literal**`.";
    const done = async () => ({
      events: [
        { kind: "done", payload: { status: "success", message: answer } },
      ],
    });
    say("c", "Hey, how much coffee should I grind?");
    db.prepare(
      "UPDATE tasks SET session='chat',turn='turn',state='working' WHERE id=1",
    ).run();
    await advance(db, db.prepare("SELECT * FROM tasks WHERE id=1").get(), done);
    assert.equal(
      db.prepare("SELECT text FROM outbox WHERE id='result:1'").get().text,
      "For *two* cups, use `**literal**`.",
    );
    assert.equal(db.prepare("SELECT count(*) n FROM outbox").get().n, 3);
    say("d", "Find a repair shop");
    db.prepare(
      "UPDATE tasks SET session='chat2',turn='slow-turn',state='working' WHERE id=2",
    ).run();
    db.prepare("UPDATE outbox SET retry=0 WHERE id='task-ack:2'").run();
    worker(db, done)();
    await until(() =>
      db.prepare("SELECT 1 FROM outbox WHERE id='result:2'").get(),
    );
    assert.equal(db.prepare("SELECT id FROM outbox WHERE id='task-ack:2'").get(), undefined);
    assert.equal(
      db.prepare("SELECT text FROM outbox WHERE id='result:2'").get().text,
      "For *two* cups, use `**literal**`.",
    );
    say("e", "Please ask me a question");
    db.prepare("UPDATE tasks SET decision=?,state='waiting' WHERE id=3").run(
      JSON.stringify({ action: "ask_human", approval_id: "abc" }),
    );
    say("f", "hi");
    assert.equal(
      db.prepare("SELECT kind FROM commands WHERE id='f'").get().kind,
      "answer",
    );
  } finally {
    db.close();
  }
});

test("a slow phone turn keeps its offered acknowledgement and delivers one readable result", async () => {
  for (const channel of ["imessage", "whatsapp"]) {
    const db = journal(":memory:");
    initActions(db);
    try {
      const incoming = { id: "linq:first", channel, text: "Start with IAM" };
      receive(db, incoming);
      receive(db, incoming);
      const ack = db.prepare("SELECT * FROM outbox WHERE id='task-ack:1'").get();
      assert.equal(ack.retry - ack.created, 2000);
      db.exec("UPDATE outbox SET state='pending'; UPDATE tasks SET session='lesson',turn='first'");
      markOffered(db, ack.id);
      const task = db.prepare("SELECT * FROM tasks").get();
      const done = async () => ({events: [{kind: "done", payload: {status: "failed",
        message: "Inspect its recorded activity.", failure_code: "execution_failed",
        failure_detail: "Model output limit reached before the response completed"}}]});
      await advance(db, task, done);
      await advance(db, task, done);
      const rows = db.prepare("SELECT * FROM outbox ORDER BY rowid").all();
      assert.equal(rows.length, 2);
      assert.match(rows[1].text, /shorter reply/);
      db.prepare("UPDATE outbox SET state='delivered' WHERE id=?").run(rows[1].id);
      const times = db.prepare("SELECT * FROM phone_delivery_times WHERE id=?").get(rows[1].id);
      assert.ok(times.accepted && times.delivered >= times.accepted);
      receive(db, {id: "linq:again", channel, text: "try again"});
      assert.equal(db.prepare("SELECT session FROM tasks WHERE id=2").get().session, "lesson");
    } finally {
      db.close();
    }
  }
});

test("phone answers render Mermaid as a frozen native PNG and preserve explicit requests for source", async () => {
  const db = journal(":memory:");
  initActions(db);
  const message = "Permissions 🔐\n\n```mermaid\nflowchart TD\nA[Engineer] -->|assumes| B[Role]\n```\n\nRead only.";
  const done = async () => ({ events: [{kind: "done", payload: {status: "success", message}}] });
  try {
    for (const [i, channel] of ["imessage", "whatsapp"].entries()) {
      const id = i + 1;
      receive(db, {id: "linq:diagram-" + id, text: "Draw the diagram", channel});
      db.prepare("UPDATE tasks SET session='diagram',turn='test' WHERE id=?").run(id);
      const task = db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
      for (let retry = 0; retry < 2; retry++) await advance(db, task, done, null, {whatsappSelfChat: true});
      const text = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + id).text;
      assert.equal(text, "Permissions 🔐\n\nRead only.");
      const rows = db.prepare("SELECT f.mime,b.bytes FROM result_delivery d JOIN result_files f ON f.id=d.file JOIN result_bytes b USING(hash) WHERE f.task=?").all(id);
      assert.equal(rows.length, 1);
      assert.equal(rows[0].mime, "image/png");
      assert.equal(Buffer.from(rows[0].bytes).subarray(0,8).toString("hex"), "89504e470d0a1a0a");
    }
    const {phoneDiagrams} = await import("./phone-diagrams.mjs");
    assert.deepEqual(await phoneDiagrams(message, "Show the Mermaid source"), {text: message, files: []});
    const invalid = await phoneDiagrams("```mermaid\ninvalid format\n```");
    assert.equal(invalid.files.length, 0);
    assert.match(invalid.text, /couldn’t preview/);
  } finally { db.close(); }
});

test("iMessage formats headings, nested lists, captions and links and attaches box sketches", async () => {
  const db = journal(":memory:");
  const message = [
    "## **Campaign** 🍵",
    "1. *Gift guide*\n   - _Slide one_",
    "> **Caption**\n> One small holiday ritual.",
    "[Collection][tea]",
    "**Sketch:**\n\n```text\n┌─────┐\n│ tea │\n└─────┘\n```",
    "~~~\n┌──────┐\n│ gift │\n└──────┘\n~~~",
    "| Post | Format |\n| --- | --- |\n| **Tea** | _Reel_ |",
    "Copy `brand**name` exactly.",
    "[tea]: <https://example.test/tea_(green)>",
  ].join("\n\n");
  const api = async () => ({events:[{kind:"done",payload:{status:"success",message}}]});
  try {
    for (const [index, request] of ["Give me campaign concepts", "Show the raw markdown"].entries()) {
      const id = index + 1;
      receive(db, {id:"linq:markdown-" + id, text:request, channel:"imessage"});
      db.prepare("UPDATE tasks SET session='test',turn='markdown',state='working' WHERE id=?").run(id);
      const task = db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
      await advance(db, task, api, null, {hosted:{origin:"https://example.test",token:"fixture"}});
    }
    const text = db.prepare("SELECT text FROM outbox WHERE id='result:1'").get().text;
    assert.equal(text, [
      "Campaign 🍵", "1. Gift guide\n  • Slide one", "“Caption\nOne small holiday ritual.”",
      "Collection — https://example.test/tea_(green)",
      "Sketch 1 is in the attached image.", "Sketch 2 is in the attached image.",
      "Post · Format\nTea · Reel", "Copy brand**name exactly.",
      "Open your private Kageha task:\nhttps://example.test/workspace/?session=test&turn=markdown&workItem=markdown&focus=result",
    ].join("\n\n"));
    assert.equal(db.prepare("SELECT text FROM outbox WHERE id='result:2'").get().text, message);
    const images = db.prepare(`SELECT f.name,b.bytes FROM result_delivery d JOIN result_files f ON f.id=d.file
      JOIN result_bytes b USING(hash) WHERE f.mime='image/png'`).all();
    assert.equal(images.length,1);
    assert.equal(images[0].name,"sketches.png");
    assert.equal(Buffer.from(images[0].bytes).subarray(0,8).toString("hex"),"89504e470d0a1a0a");
  } finally { db.close(); }
});

test("a phone progress question reads recorded status and avoids raw completion notes", async () => {
  const db = journal(":memory:");
  initActions(db);
  try {
    const latest = "I found the real packaging, but haven’t added it to the slide yet.";
    const note = latest + "\n\nStill unmet:\n- updated_slide: Add the actual photo. (blocked): The two images have not been combined.";
    receive(db, {id:"linq:edit",channel:"imessage",text:"Add the real product photo"});
    db.exec("UPDATE tasks SET session='image',turn='preview',state='working'");
    await advance(db,db.prepare("SELECT * FROM tasks").get(),async()=>({
      events:[{kind:"done",payload:{status:"unverified",message:note}}],
    }),null);
    assert.equal(db.prepare("SELECT text FROM outbox WHERE id='result:1'").get().text,latest);
    assert.equal(receive(db, {id:"linq:progress",channel:"imessage",text:"So are you working on that?"}),latest);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,1);
  } finally { db.close(); }
});

test("messaging preserves emoji sequences and keeps emoji reactions outside approvals", () => {
  const db = journal(":memory:");
  initActions(db);
  try {
    const say = (id, text, quotedReceipt) =>
      receive(db, { id: "linq:" + id, channel: "imessage", text, quotedReceipt });
    const complex = ["👩🏽‍🚀", "🫱🏽‍🫲🏻", "👨🏾‍👩🏻‍👧🏿‍👦🏼", "🇨🇦", "🏳️‍🌈", "#️⃣", "❤️‍🔥"];
    assert.equal(say("hello", "👋🏽 hi " + complex.join("")), "Hey 👋 What’s on your mind?");
    assert.equal(say("thanks", "Thanks!" + complex.join("")), "Anytime 😊");
    assert.equal(say("ack", "👍🏿"), "Got it.");
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n, 0);

    const request = "Keep these exact characters " + complex.join(" ") + " in the reply.";
    say("request", request);
    assert.equal(db.prepare("SELECT text FROM tasks").get().text, request);
    const decision = { action: "browser_click", approval_id: "abc" };
    db.prepare("UPDATE tasks SET state='waiting',decision=? WHERE id=1").run(JSON.stringify(decision));
    notice(db, "decision:1:abc", "imessage", "May I submit this form?");
    db.prepare("UPDATE outbox SET state='sent',receipt='prompt' WHERE id='decision:1:abc'").run();
    assert.match(say("emoji", "✅", "prompt"), /wait for your approval/i);
    assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n, 0);
    say("explicit", "yes", "prompt");
    assert.equal(db.prepare("SELECT kind FROM commands").get().kind, "approval");
    assert.equal(messagePreview("a".repeat(89) + complex[0], 90), "a".repeat(89));

    for (const sequence of complex) {
      const id = "result:emoji-" + sequence;
      const message = "x".repeat(1199) + sequence + "y".repeat(1210);
      notice(db, id, "imessage", message);
      const chunks = () => db.prepare("SELECT text FROM outbox WHERE id=? OR id LIKE ? ORDER BY rowid")
        .all(id, id + ":%").map((r) => r.text);
      assert.equal(chunks().join(""), message);
      assert.ok(chunks().some((chunk) => chunk.includes(sequence)));
      const original = chunks();
      notice(db, id, "imessage", "different ".repeat(700));
      assert.deepEqual(chunks(), original);
    }
  } finally {
    db.close();
  }
});

test("phone chats use the actual update, ask one question and deliver the answer once", async () => {
  for (const channel of ["whatsapp", "imessage", "sms"]) {
    const db = journal(":memory:");
    try {
      initActions(db);
      const say = (id, text) => receive(db, {id,channel,text});
      const task = () => db.prepare("SELECT * FROM tasks").get();
      const bubble = id => db.prepare("SELECT text FROM outbox WHERE id=?").get(id)?.text;
      say("hello","hey");
      assert.match(bubble("ack:hello"), /Hey/);
      assert.equal(task(), undefined);
      say("job","Update my résumé");
      db.exec("UPDATE tasks SET session='chat',turn='turn',state='working'");
      const text = "I’m reading the résumé you sent.";
      await advance(db,task(),async () => ({events:[{kind:"assistant_narrative",payload:{text}}]}));
      assert.equal(bubble("task-ack:1"),text);
      assert.equal(say("check","Are you there?"),text);
      const pending = {action:"ask_human",approval_id:"pick",question:"Which city should I use?"};
      const api = async route => route.includes("/questions/") ? {} : {events:[],live:{pending_approval:pending}};
      await advance(db,task(),api);
      assert.equal(bubble("decision:1:pick"),pending.question);
      say("city","Vancouver");
      worker(db,api)();
      await until(() => db.prepare("SELECT 1 FROM commands WHERE state='done'").get());
      assert.equal(bubble("ack:city"),undefined);
      assert.equal(bubble("applied:city"),undefined);
      await advance(db,task(),async () => ({events:[{kind:"done",payload:{status:"success",message:"Your **draft** is ready."}}]}));
      assert.equal(bubble("result:1"),channel === "whatsapp" ? "Your *draft* is ready." : "Your draft is ready.");
    } finally { db.close(); }
  }
});

test("iMessage uses the exact official product photo for a continuing turn or asks once", async t => {
  const entry = {
    brand: "Kageha", product: "Signature Ceremonial Matcha", aliases: ["Signature Ceremonial"],
    productUrl: "https://store.example/products/signature-ceremonial",
    imageUrl: "https://store.example/images/signature-ceremonial.png",
  };
  const image = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jX1YAAAAASUVORK5CYII=", "base64");
  const question = {
    action: "ask_human", approval_id: "photo",
    question: "Can you send the original Signature Ceremonial product photo or a link to it for the final slides?",
  };
  for (const available of [true, false]) {
    await t.test(available ? "official photo found" : "official photo unavailable", async t => {
      const db = journal(":memory:");
      try {
        configureContinuity(db, "imessage");
        const task = () => db.prepare("SELECT * FROM tasks WHERE id=1").get();
        const prompt = () => db.prepare("SELECT text FROM outbox WHERE id='decision:1:photo'").get();
        db.exec(`INSERT INTO tasks(id,request,text,channel,session,turn,state)
          VALUES (1,'req','Go','imessage','matcha','slides','working');
          INSERT INTO personal_work(id,objective,revision,current_task,updated)
          VALUES (1,'Create the holiday slides with the Kageha Signature Ceremonial tin',1,1,0);
          INSERT INTO personal_work_runs VALUES (1,1,1,NULL,'execution');`);
        const fetchMock = t.mock.method(globalThis, "fetch", async url => {
          assert.equal(String(url), entry.imageUrl);
          return available
            ? new Response(image, { headers: { "Content-Type": "image/png" } })
            : new Response(null, { status: 404 });
        });
        const uploads = [];
        const answers = [];
        const api = async (route, data) => {
          if (route.startsWith("/api/sessions/matcha/upload?sha256=")) {
            uploads.push(Buffer.from(await data.get("file").arrayBuffer()));
            return { path: "inputs/verified-signature-ceremonial.png" };
          }
          if (route === "/api/sessions/matcha/questions/photo") {
            answers.push(data.answer);
            return { ok: true };
          }
          assert.match(route, /sessions\/matcha\/events\?turn_id=slides/);
          return { events: [], live: answers.length ? {} : { pending_approval: question } };
        };
        for (let poll = 0; poll < 2; poll++) {
          await advance(db, task(), api, undefined, { officialProductPhotos: [entry] });
        }
        assert.equal(fetchMock.mock.callCount(), 1);
        assert.equal(task().state, available ? "working" : "waiting");
        assert.deepEqual(uploads, available ? [image] : []);
        if (available) {
          assert.equal(answers.length, 1);
          assert.ok(answers[0].includes(entry.imageUrl));
          assert.ok(answers[0].includes("inputs/verified-signature-ceremonial.png"));
          assert.equal(prompt(), undefined);
        } else {
          assert.deepEqual(answers, []);
          assert.equal(prompt()?.text, question.question);
        }
      } finally { db.close(); }
    });
  }
});

test("iMessage attaches the linked preview for visual edits and execution only", async t => {
  const activeBytes = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAACXBIWXMAAAPoAAAD6AG1e1JrAAAAD0lEQVQImWNgiPIEIQgFABC+Ao3N9HKNAAAAAElFTkSuQmCC","base64");
  const unrelatedBytes = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAACXBIWXMAAAPoAAAD6AG1e1JrAAAAEklEQVQImWNYN8N63QxrBggFACv2BgWihxZmAAAAAElFTkSuQmCC","base64");
  const cases = [
    ["Use that preview and put the official tin beside the bowl.", true],
    ["Actually, a white tin.", true],
    ["Change the background to silver.", true],
    ["The person in the photo looks A.I. generated, use natural lighting and a realistic expression.", true],
    ["Change only the text on the preview to navy.", true],
    ["Go", true],
    ["Give me the final slides", true],
    ["Use subagents to research", false],
    ["Actually, use two real subagents to investigate the original product.", false],
    ["Review the preview and tell me which colors it uses.", false],
    ["Actually, just the caption in plain text.", false],
  ];
  for (const [instruction, shouldAttach] of cases) {
    await t.test(instruction, async () => {
      const db = journal(":memory:");
      try {
        configureContinuity(db, "imessage");
        const say = (id,text,extra = {}) => receive(db,{id,channel:"imessage",text,...extra});
        async function savePreview(id, label, bytes) {
          say("preview:" + id, "Prepare a preview for the " + label + " slides.", {
            topicChoice:{work:null,label,reason:"new-topic"},
          });
          db.prepare("UPDATE tasks SET session=?,turn='preview',state='working' WHERE id=?").run(label,id);
          bindTopicSession(db,id,label);
          const task = db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
          const ref = "artifacts/" + label + ".png";
          const api = async route => {
            assert.match(route, /\/events\?/);
            return { events:[{kind:"done",payload:{
              status:"success",message:"Here’s the preview. [Preview](" + ref + ")",
              artifacts:[ref],
            }}] };
          };
          api.file = async () => bytes;
          await advance(db,task,api);
          db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?")
            .run(label + "-preview","result:" + id);
        }
        await savePreview(1,"holiday",activeBytes);
        await savePreview(2,"spring",unrelatedBytes);
        // Quote the plan for terse execution when another topic was seen more recently.
        const execution = instruction === "Go" || instruction === "Give me the final slides";
        if (execution) {
          say("plan","Make the final slides with the preview and add the official product tin.",{
            topicChoice:{work:1,label:"holiday",reason:"classified"},
          });
          db.exec("UPDATE tasks SET state='success',progress='Plan: use the holiday preview and official tin',turn='plan' WHERE id=3");
          notice(db,"result:3","imessage","Plan: use the holiday preview and official tin.");
          db.exec("UPDATE outbox SET state='delivered',receipt='holiday-plan' WHERE id='result:3'");
        }
        say("followup",instruction,execution ? {quotedReceipt:"holiday-plan"} : {
          topicChoice:{work:1,label:"holiday",reason:"classified"},
          ...(instruction === "Use subagents to research" && {quotedReceipt:"holiday-preview"}),
        });
        const task = db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").get();
        assert.equal(task.id,execution ? 4 : 3);
        assert.equal(task.session,"holiday");
        const uploads = [];
        let admitted;
        const api = async (route,data) => {
          if (route.includes("/requests/")) throw Object.assign(Error("Unknown request"),{status:404});
          if (route === "/api/permissions") return {};
          if (route === "/api/chat/stream") {
            admitted = data;
            return {turn_id:"followup"};
          }
          if (route === "/api/sessions/holiday/upload?sha256=" + createHash("sha256").update(activeBytes).digest("hex")) {
            uploads.push(Buffer.from(await data.get("file").arrayBuffer()));
            return {path:"inputs/pinned-holiday-preview.png"};
          }
          assert.match(route,/\/events\?turn_id=followup/);
          return {events:[]};
        };
        await advance(db,task,api);
        assert.equal(admitted.session_id,"holiday");
        assert.deepEqual(uploads,shouldAttach ? [activeBytes] : []);
        assert.deepEqual(admitted.attachments ?? [],shouldAttach ? ["inputs/pinned-holiday-preview.png"] : []);
        if (shouldAttach) assert.match(admitted.message,/Saved editing references:\n- inputs\/pinned-holiday-preview\.png/);
      } finally {
        db.close();
      }
    });
  }
});

test("WhatsApp attention pings never start or steer work, even after an earlier job", () => {
  const db = journal(":memory:");
  try {
    initActions(db);
    const say = (id, text) => receive(db, { id, channel: "whatsapp", text });
    say("old", "Prepare the application draft");
    db.exec("UPDATE tasks SET session='draft',state='success'");
    for (const [id, text] of [["ping", "Oye"], ["again", "??"], ["again", "??"]]) {
      assert.equal(say(id, text), "I’m here 👋 What’s up?");
    }
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 1);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE 'ack:%'").get().n, 2);
    say("next", "Oye, find the document");
    assert.match(say("queued", "??"), /queued/);
    assert.equal(db.prepare("SELECT id FROM outbox WHERE id='task-ack:2'").get(), undefined);
    db.exec("UPDATE tasks SET state='working' WHERE id=2");
    assert.match(say("working", "?"), /working/);
    db.prepare("UPDATE tasks SET state='waiting',decision=? WHERE id=2")
      .run(JSON.stringify({action: "ask_human", question: "Which document?"}));
    assert.equal(say("waiting", "??"), "Which document?");
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n, 0);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 2);
  } finally {
    db.close();
  }
});

test("signed SMS and WhatsApp, paired Mac and PIN-authenticated calls", async () => {
  const db = journal(":memory:");
  const server = createService(cfg, db, {
    api: async () => {
      throw Error("fixture offline");
    },
    client: { messages: { create: async () => ({ sid: "test" }) } },
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const base = "http://127.0.0.1:" + server.address().port;
  const post = (route, p, signature) =>
    fetch(base + route, {
      method: "POST",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded",
        "X-Twilio-Signature":
          signature ??
          twilio.getExpectedTwilioSignature(cfg.auth, cfg.publicUrl + route, p),
      },
      body: new URLSearchParams(p),
    });
  try {
    const p = {
      AccountSid: cfg.sid,
      From: cfg.ownerPhone,
      To: cfg.number,
      MessageSid: "SMfixture",
      Body: "Find a dentist",
    };
    assert.equal((await post("/carrier/message", p, "invalid")).status, 403);
    assert.equal(
      (await post("/carrier/message", { ...p, From: "+15551112222" })).status,
      403,
    );
    assert.equal((await post("/carrier/message", p)).status, 200);
    await post("/carrier/message", p);
    assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n, 1);
    const wa = {
      ...p,
      From: "whatsapp:" + cfg.ownerPhone,
      To: cfg.wa,
      MessageSid: "SMfixture2",
      Body: "Only after four",
    };
    assert.equal((await post("/carrier/message", wa)).status, 200);
    assert.equal(db.prepare("SELECT task FROM commands").get().task, 1);
    const v = {
      AccountSid: cfg.sid,
      From: cfg.ownerPhone,
      To: cfg.number,
      CallSid: "CAfixture",
    };
    assert.match(await (await post("/carrier/voice", v)).text(), /PIN/);
    assert.match(
      await (
        await post("/carrier/voice", { ...v, Digits: cfg.voicePin })
      ).text(),
      /How can I help/,
    );
    assert.match(
      await (
        await post("/carrier/voice?step=1", {
          ...v,
          SpeechResult: "What is the status?",
        })
      ).text(),
      /dentist/i,
    );
    const bridge = await fetch(base + "/bridge/receive", {
      method: "POST",
      headers: { Authorization: "Bearer " + cfg.bridgeToken },
      body: JSON.stringify({
        sender: cfg.macOwner,
        id: "mac1",
        text: "status",
      }),
    });
    assert.match((await bridge.json()).reply, /dentist/);
  } finally {
    server.close();
    await once(server, "close");
    db.close();
  }
});

test("a vendor call needs the exact owner decision and reports its spoken result; a digest sends once", async () => {
  const db = journal(":memory:");
  initActions(db);
  try {
    const message = (id, text) => receive(db, { id, channel: "sms", text });
    message("start", "Call the repair shop");
    db.prepare(
      "UPDATE tasks SET session='vendor',state='working' WHERE id=1",
    ).run();
    const { request } = db
      .prepare("SELECT request FROM tasks WHERE id=1")
      .get();
    const source = {
      session: "vendor",
      turn: createHash("sha256")
        .update("vendor:" + request)
        .digest("hex")
        .slice(0, 32),
    };
    const phone = "+15550000002",
      question = "When can I collect the repaired bike?";
    const call = action(db, cfg, {
      ...source,
      id: "call",
      action: "personal_call",
      arguments: { phone, message: question },
    });
    const calls = [];
    const transport = carrier(db, cfg, {
      calls: {
        create: async (args) => {
          calls.push(args);
          return { sid: "CAvendor" };
        },
      },
    });
    const read = () =>
      db.prepare("SELECT * FROM calls WHERE id=?").get(call.id);
    await transport.dial(read());
    assert.equal(calls.length, 0);
    message("decision", "approve #1 " + call.id);
    await transport.dial(read());
    await transport.dial(read());
    assert.equal(calls.length, 1);
    const params = {
      AccountSid: cfg.sid,
      From: cfg.number,
      To: phone,
      CallSid: "CAvendor",
    };
    const hook = new URL(calls[0].url),
      end = new URL(calls[0].statusCallback);
    assert.match(
      transport.incoming(hook.pathname, hook, params),
      /automated personal assistant/,
    );
    transport.incoming(hook.pathname, hook, {
      ...params,
      SpeechResult: "Tomorrow after ten.",
    });
    transport.incoming(end.pathname, end, {
      ...params,
      CallStatus: "completed",
    });
    assert.match(
      message("receipt", "status #1"),
      /completed: Tomorrow after ten/,
    );
    action(db, cfg, {
      ...source,
      id: "digest",
      action: "personal_digest",
      arguments: { note: "Shop opens at ten." },
    });
    const now = new Date("2026-06-15T19:00:00Z");
    flushDigest(db, "UTC", 18, now);
    flushDigest(db, "UTC", 18, now);
    assert.equal(
      db
        .prepare("SELECT COUNT(*) AS n FROM outbox WHERE id LIKE 'digest:%'")
        .get().n,
      1,
    );
  } finally {
    db.close();
  }
});

test(
  "real Rust admission stays responsive while another turn is occupied for sixty seconds",
  { skip: !process.env.KAGEHA_LOOP_BIN, timeout: 150000 },
  async () => {
    const temp = fs.mkdtempSync(path.join(os.tmpdir(), "personal-loop-"));
    const db = journal(path.join(temp, "personal.sqlite"));
    const token = "fixture-only-private-token-at-least-32-characters";
    let release,
      entered = false,
      hasTools = false,
      scheduledDigest = false;
    const hold = new Promise((r) => {
      release = r;
    });
    const model = http.createServer(async (req, res) => {
      let buf = "";
      for await (const b of req) buf += b;
      const input = JSON.parse(buf);
      const user = input.messages.findLast((m) => m.role === "user");
      if (input.tools?.length) {
        hasTools ||= input.tools.some(
          (t) => t.function.name === "personal_follow_up",
        );
        if (JSON.stringify(user).includes("dentist fixture") && !entered) {
          entered = true;
          await hold;
        }
      }
      if (
        input.tools?.some((t) => t.function.name === "personal_digest") &&
        JSON.stringify(user).includes("two plus two") &&
        !scheduledDigest
      ) {
        scheduledDigest = true;
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            choices: [
              {
                message: {
                  role: "assistant",
                  content: null,
                  tool_calls: [
                    {
                      id: "digest-proof",
                      type: "function",
                      function: {
                        name: "personal_digest",
                        arguments: JSON.stringify({
                          note: "Fixture grounded digest",
                        }),
                      },
                    },
                  ],
                },
                finish_reason: "tool_calls",
              },
            ],
          }),
        );
        return;
      }
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          choices: [
            {
              message: {
                role: "assistant",
                content: input.tools?.length ? "Fixture answer." : "{}",
              },
              finish_reason: "stop",
            },
          ],
        }),
      );
    });
    model.listen(0, "127.0.0.1");
    await once(model, "listening");
    let child,
      server,
      logs = "";
    try {
      const work = path.join(temp, "workspace");
      fs.mkdirSync(work);
      fs.mkdirSync(path.join(temp, "legacy"));
      let api;
      server = createService(
        { ...cfg, sid: "", toolToken: token, backendToken: token, personalContinuity: true },
        db,
        { api: (...args) => api(...args) },
      );
      server.listen(0, "127.0.0.1");
      await once(server, "listening");
      const env = {
        ...process.env,
        ...credentialFixture(temp),
        ...isolatedModelFixture(temp),
        KAGEHA_SERVER_TOKEN: token,
        KAGEHA_LEGACY_SESSIONS_DIR: path.join(temp, "legacy"),
        KAGEHA_PROVIDER_URL:
          "http://127.0.0.1:" + model.address().port + "/v1/chat/completions",
        KAGEHA_MODEL: "personal-fixture",
        KAGEHA_PERSONAL_GATEWAY: "http://127.0.0.1:" + server.address().port,
        KAGEHA_PERSONAL_TOKEN: token,
      };
      child = spawn(
        process.env.KAGEHA_LOOP_BIN,
        ["serve", work, path.join(temp, "state"), "127.0.0.1:0"],
        { env, stdio: ["ignore", "pipe", "pipe"] },
      );
      for (const file of [child.stdout, child.stderr])
        file.on("data", (b) => {
          logs += b;
        });
      const host = await until(() => logs.match(/listening on ([^\s]+)/)?.[1]);
      api = backend("http://" + host, token);
      let now = performance.now();
      receive(db, {
        id: "local1",
        channel: "imessage",
        text: "dentist fixture",
      });
      assert(performance.now() - now < 1000);
      await until(() => entered);
      await until(
        () => db.prepare("SELECT turn FROM tasks WHERE id=1").get().turn,
      );
      now = performance.now();
      assert.match(
        receive(db, { id: "voice", channel: "voice", text: "status" }, true),
        /dentist fixture/,
      );
      assert(performance.now() - now < 2000);
      receive(db, { id: "change", channel: "whatsapp", text: "Only after 4" });
      receive(db, {
        id: "parallel",
        channel: "sms",
        text: "What is two plus two?",
      });
      await until(() =>
        db.prepare("SELECT 1 FROM outbox WHERE id='result:2'").get(),
      );
      await until(() =>
        db
          .prepare("SELECT 1 FROM commands WHERE id='change' AND state='done'")
          .get(),
      );
      assert(
        db
          .prepare("SELECT 1 FROM action_receipts WHERE result LIKE '%queued%'")
          .get(),
        "Rust must actually invoke the personal companion",
      );
      const pdf = Buffer.from("%PDF-1.4\nRésumé attachment fixture\n%%EOF");
      receive(db, {id: "resume-test", channel: "whatsapp", text: "Read this résumé", document: {
        name: "resume.pdf", mime: "application/pdf", bytes: pdf,
      }});
      await until(() => db.prepare("SELECT 1 FROM outbox WHERE id='result:3'").get());
      const uploaded = db.prepare("SELECT session,path FROM incoming_files WHERE id='resume-test'").get();
      assert.ok(uploaded.path.startsWith("inputs/"));
      assert.deepEqual(await api.file("/api/sessions/" + uploaded.session + "/files/" + uploaded.path), pdf);
      await pause(60000);
      release();
      await until(() =>
        db.prepare("SELECT 1 FROM outbox WHERE id='result:1'").get(),
      );
      assert(
        hasTools,
        "Personal tools must be offered on the ordinary Rust turn",
      );
    } catch (e) {
      console.error(logs.slice(-800));
      throw e;
    } finally {
      release();
      if (server) {
        server.close();
        await once(server, "close");
      }
      if (child && child.exitCode === null) {
        const exit = once(child, "exit");
        child.kill();
        await exit;
      }
      model.close();
      await once(model, "close");
      db.close();
      fs.rmSync(temp, { recursive: true, force: true });
    }
  },
);

test("plain WhatsApp replies answer only the last delivered question, including with two tasks waiting", async () => {
  const { linkedWhatsApp } = await import("../whatsapp-qr/personal.mjs");
  const db = journal(":memory:");
  const dir = fs.mkdtempSync(path.join(os.tmpdir(),"wa-decision-"));
  const ev = new EventEmitter();
  const owner = "15550000000@s.whatsapp.net";
  const stop = linkedWhatsApp(db,dir,receive,() => {
    setImmediate(() => ev.emit("connection.update",{connection:"open"}));
    return {ev,user:{id:owner},sendPresenceUpdate:async()=>{},relayMessage:async()=>{},end(){}};
  });
  const prompt = (id, action) => {
    const pending = {approval_id:"key-"+id,action,detail:action==="browser_fill"
      ? "browser_fill on https://example.org using observed control First Name"
      : "Copy resume.pdf from an earlier chat into this chat"};
    db.prepare("INSERT INTO tasks(id,text,channel,state,decision) VALUES(?,?,'whatsapp','waiting',?)").run(id,"Apply",JSON.stringify(pending));
    notice(db,"decision:"+id+":"+pending.approval_id,"whatsapp",pending.detail+"\nReply yes or no.");
  };
  const send = (id,text,time) => ev.emit("messages.upsert",{type:"notify",messages:[{
    key:{fromMe:true,remoteJid:owner,id},message:{conversation:text},messageTimestamp:Math.floor(time/1000)
  }]});
  const focus = () => JSON.parse(db.prepare("SELECT value FROM meta WHERE id='wa-reply-prompt'").get()?.value || "null");
  try {
    prompt(55,"browser_fill");
    prompt(56,"attach_past_file");
    await until(() => db.prepare("SELECT receipt FROM outbox WHERE id='decision:56:key-56'").get().receipt);
    send("out-of-order","Yes",focus().sentAt-1000);
    await until(() => db.prepare("SELECT receipt FROM outbox WHERE id LIKE '%:confirm-%'").get()?.receipt);
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,0);
    const sentAt = focus().sentAt + 1000;
    send("plain","Yes",sentAt);
    send("plain","Yes",sentAt);
    await until(() => db.prepare("SELECT 1 FROM commands").get());
    const [cmd] = db.prepare("SELECT task,text,decision FROM commands").all();
    assert.equal(cmd.task,56);
    assert.equal(cmd.text,"approve key-56");
    assert.equal(JSON.parse(cmd.decision).action,"attach_past_file");
    send("repeat","Yes",sentAt+1000);
    await until(() => db.prepare("SELECT 1 FROM inbox WHERE id='wa-self:repeat'").get());
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,1);
    prompt(57,"browser_fill");
    await until(() => db.prepare("SELECT receipt FROM outbox WHERE id='decision:57:key-57'").get()?.receipt);
    send("decline","No",focus().sentAt+1000);
    await until(() => db.prepare("SELECT 1 FROM commands WHERE task=57").get());
    assert.equal(db.prepare("SELECT text FROM commands WHERE task=57").get().text,"deny key-57");
    assert.equal(db.prepare("SELECT count(*) n FROM commands WHERE task=55").get().n,0);
  } finally {
    stop(); db.close(); fs.rmSync(dir,{recursive:true,force:true});
  }
});

test("a quoted WhatsApp decision is bound to the exact delivered approval", async () => {
  const db = journal(":memory:");
  try {
    const {selfInput} = await import("../whatsapp-qr/personal.mjs");
    const owner = "15555550100@s.whatsapp.net";
    receive(db, {id:"start", channel:"whatsapp", text:"Prepare a draft"});
    db.exec("UPDATE tasks SET session='chat', turn='turn', state='working'");
    const pending = {action:"browser_fill", approval_id:"original", detail:"browser_fill on https://example.org/jobs/1 using observed control First Name"};
    const decisions = [];
    const api = async (url, data) => {
      if (url === "/api/approvals") {
        decisions.push(data);
        return {approved:data.approved};
      }
      return {events:[], live:{pending_approval:pending}};
    };
    const cfg = {whatsappSelfChat:true};
    await advance(db, db.prepare("SELECT * FROM tasks").get(), api, null, cfg);
    const bubble = db.prepare("SELECT id,text FROM outbox WHERE id LIKE 'decision:%'").get();
    assert.match(bubble.text, /May I fill in “First Name”/);
    assert.doesNotMatch(bubble.text, /original|#1/);
    db.prepare("UPDATE outbox SET state='sent',receipt='message-id' WHERE id=?").run(bubble.id);
    assert.match(receive(db,{id:"wa-self:plain",channel:"whatsapp",text:"yes"}), /First Name[\s\S]+Reply yes or no/);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 1);
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n, 0);
    const reply = (id, text) => receive(db, {id,channel:"whatsapp",...selfInput({
      key:{id,remoteJid:owner,fromMe:true},
      message:{extendedTextMessage:{text, contextInfo:{stanzaId:"message-id"}}}
    }, [owner], {hasId:()=>false})});
    reply("owner-answer","Yes");
    reply("owner-answer","Yes");
    worker(db,api,null,cfg)();
    await until(() => db.prepare("SELECT 1 FROM commands WHERE state='done'").get());
    assert.deepEqual(decisions,[{approval_id:"original",approved:true,scope:"once"}]);
    assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE 'applied:%'").get().n, 0);
    pending.approval_id = "later";
    await advance(db,db.prepare("SELECT * FROM tasks").get(),api,null,cfg);
    assert.match(reply("late-reply","No"), /expired/);
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,1);
  } finally { db.close(); }
});

test("a completed turn delivers named files, a readable Markdown preview, an inline image and an isolated web link", async () => {
  const db = journal(":memory:");
  const pages = pageServer(db);
  pages.listen(0, "127.0.0.1");
  await once(pages, "listening");
  const shareOrigin = "http://127.0.0.1:" + pages.address().port;
  try {
    receive(db, { id: "incoming", channel: "whatsapp", text: "Make a brief" });
    db.prepare(
      "UPDATE tasks SET session='session',turn='turn',state='working' WHERE id=1",
    ).run();
    const task = db.prepare("SELECT * FROM tasks WHERE id=1").get();
    const entries = {
      "brief.md": "# Brief\n\n**Ready** [source](https://example.com)",
      "photo.png": "png-bytes",
      "letter.pdf": "pdf-bytes",
      "index.html": "<!doctype html><title>Shared page</title>",
    };
    const artifacts = [
      ...Object.keys(entries).map((n) => "workspace/outputs/" + n),
      "workspace/notes/private.md",
      "workspace/outputs/../private",
      "workspace/outputs/brief.md",
      "workspace/outputs/render.err",
      "workspace/outputs/brief.csv",
    ];
    const api = async () => ({
      events: [
        {
          kind: "done",
          payload: {
            status: "success",
            message: "Your brief and brief.csv",
            turn_artifacts: artifacts,
          },
        },
      ],
    });
    api.file = async (route) => {
      const value = entries[route.split("/").at(-1)];
      if (value === undefined) throw Object.assign(Error("File missing"), {status:404});
      return Buffer.from(value);
    };
    await advance(db, task, api, null, { shareOrigin, whatsappSelfChat: true });
    const rows = db.prepare("SELECT id,text FROM outbox ORDER BY rowid").all();
    assert.ok(!rows.some(r => r.text.includes("render.err")));
    assert.ok(rows.some(r => r.text === "brief.csv is no longer available."));
    const file = (name) => attachment(db, rows.find((r) => r.text === name).id);
    assert.equal(
      whatsappMedia(file("photo.png").bytes, "photo.png", "image/png").image
        .length,
      9,
    );
    assert.equal(
      whatsappMedia(file("letter.pdf").bytes, "letter.pdf", "application/pdf")
        .fileName,
      "letter.pdf",
    );
    assert.ok(
      rows.some(
        (r) =>
          r.text.includes("*Brief*") &&
          r.text.includes("*Ready* source — https://example.com"),
      ),
    );
    assert.equal(db.prepare("SELECT count(*) n FROM result_files").get().n, 4);
    const url = rows
      .find((r) => r.text.startsWith("index.html\n"))
      .text.split("\n")[1];
    const res = await fetch(url);
    assert.match(res.headers.get("Content-Security-Policy"), /sandbox/);
    assert.equal(await res.text(), entries["index.html"]);
    assert.equal((await fetch(shareOrigin + "/internal/health")).status, 404);
    assert.equal((await fetch(url + "x")).status, 404);
    await advance(db, task, api, null, { shareOrigin, whatsappSelfChat: true });
    assert.equal(
      db.prepare("SELECT count(*) n FROM outbox").get().n,
      rows.length,
    );
    receive(db, { id: "again", channel: "imessage", text: "/files #1" });
    worker(
      db,
      async () => {
        throw Error("should use saved bytes");
      },
      null,
      { shareOrigin },
    )();
    await until(() =>
      db.prepare("SELECT 1 FROM result_requests WHERE state='done'").get(),
    );
    assert.ok(
      db
        .prepare(
          "SELECT 1 FROM outbox WHERE channel='imessage' AND text='letter.pdf'",
        )
        .get(),
    );
  } finally {
    pages.close();
    db.close();
  }
});

test("a rejected phone admission resumes once after the model becomes ready, even if acceptance was lost", async () => {
  const db = journal(":memory:");
  initActions(db);
  try {
    receive(db, {id: "linq:model-start", channel: "imessage", text: "Draw the diagram"});
    db.exec("UPDATE tasks SET session='lesson'");
    const task = db.prepare("SELECT * FROM tasks").get();
    let acceptedId;
    let starts = 0;
    const api = async (route, data) => {
      if (route.endsWith("/requests/" + task.request)) return {receipt: {
        state: "rejected", turn_id: "", message: "This model is unavailable in the local Codex account",
      }};
      if (route.endsWith("/requests/" + acceptedId)) return {receipt: {state: "accepted", turn_id: "turn"}};
      if (route.includes("/requests/")) throw Object.assign(Error("Unknown admission"), {status: 404});
      if (route === "/api/permissions") return {};
      if (route === "/api/chat/stream") {
        acceptedId = data.client_request_id;
        starts++;
        throw Error("Lost response");
      }
      if (route.includes("/events?")) return {events: [{kind: "done", payload: {status: "success", message: "Draft → Review → Done"}}]};
      throw Error("Unexpected request " + route);
    };
    await assert.rejects(() => advance(db, task, api), /Lost response/);
    await advance(db, task, api);
    assert.notEqual(acceptedId, task.request);
    assert.equal(starts, 1);
    assert.equal(db.prepare("SELECT state FROM tasks").get().state, "success");
  } finally { db.close(); }
});

test("Personal honors configured Full access on interactive tasks and keeps Ask on background work", async () => {
  for (const [config, background, permission] of [
    [{}, false, { profile: "ask" }],
    [{ permissionProfile: "full" }, false, { profile: "full", confirm_full: true }],
    [{ permissionProfile: "full" }, true, { profile: "ask" }],
  ]) {
    const db = journal(":memory:");
    try {
      receive(db, { id: "permission-task", channel: "imessage", text: "Inspect the sample report" });
      if (background) db.exec("UPDATE tasks SET request='watch-permission-test'");
      let permissions;
      const api = async (route, body) => {
        if (route === "/api/sessions") return { session_id: "personal" };
        if (route.includes("/requests/")) throw Object.assign(Error("missing"), { status: 404 });
        if (route === "/api/permissions") {
          permissions = body;
          return {};
        }
        if (route === "/api/chat/stream") {
          assert.deepEqual(permissions, { session_id: "personal", ...permission });
          return { turn_id: "turn" };
        }
        if (route.includes("/events?")) return { events: [], next_after: 0 };
        throw Error("Unexpected request " + route);
      };
      await advance(db, db.prepare("SELECT * FROM tasks").get(), api, null, config);
      assert.equal(db.prepare("SELECT turn FROM tasks").get().turn, "turn");
    } finally {
      db.close();
    }
  }
});

test("personal channel turns use the configured Rust executor chain", async () => {
  const db = journal(":memory:");
  try {
    receive(db, {id:"channel-model", channel:"whatsapp", text:"Read my résumé"});
    const models = ["cloud-primary", "other-provider"];
    const api = async (route, body) => {
      if (route === "/api/sessions") return {session_id:"personal"};
      if (route.includes("/requests/")) throw Object.assign(Error("missing"), {status:404});
      if (route === "/api/chat/stream") {
        assert.equal(body.model, models[0]);
        assert.deepEqual(body.model_roles.executor, models);
        return {turn_id:"turn"};
      }
      if (route.includes("/events?")) return {events:[], next_after:0};
      return {};
    };
    await advance(db, db.prepare("SELECT * FROM tasks").get(), api, null, {channelModels:models});
    assert.equal(db.prepare("SELECT turn FROM tasks").get().turn, "turn");
  } finally { db.close(); }
});

test("an addressed request reaches the existing agent on the shared Rust backend", async () => {
  const db = journal(":memory:");
  try {
    receive(db, {
      id: "agent",
      channel: "whatsapp",
      text: "/agent sterling Draft a letter",
    });
    const calls = [];
    const shared = async (route, body) => {
      calls.push([route, body]);
      if (route === "/api/agents")
        return { agents: [{ id: "sterling", name: "Sterling" }] };
      if (route === "/api/sessions") return { session_id: "shared" };
      if (route.includes("/requests/"))
        throw Object.assign(Error("missing"), { status: 404 });
      if (route === "/api/chat/stream") return { turn_id: "turn" };
      if (route.includes("/events?"))
        return {
          events: [
            { kind: "done", payload: { status: "success", message: "Ready" } },
          ],
        };
      return {};
    };
    worker(
      db,
      async () => {
        throw Error("wrong backend");
      },
      null,
      {channelModels:["personal-only"]},
      shared,
    )();
    await until(() =>
      db.prepare("SELECT 1 FROM tasks WHERE state='success'").get(),
    );
    assert.equal(
      calls.find((c) => c[0] === "/api/sessions")[1].persona_id,
      "sterling",
    );
    assert.equal(
      calls.find((c) => c[0] === "/api/chat/stream")[1].message,
      "Draft a letter",
    );
    assert.equal(calls.find((c) => c[0] === "/api/chat/stream")[1].model, undefined);
  } finally {
    db.close();
  }
});

test("iMessage retrieves the attachment bytes and carrier WhatsApp sends a media URL", async () => {
  const db = journal(":memory:");
  const input = Buffer.from("office document bytes");
  const document = {
    ref: "workspace/outputs/notes.docx",
    name: "notes.docx",
    mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    hash: createHash("sha256").update(input).digest("hex"),
    bytes: input,
  };
  const profile = { ...cfg, shareOrigin: "https://files.example" };
  const sends = [];
  const client = {
    messages: {
      create: async (args) => {
        sends.push(args);
        return { sid: "test-receipt" };
      },
    },
  };
  const server = createService(profile, db, { api: async () => ({}), client });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    for (const channel of ["imessage", "whatsapp", "sms"])
      queueResults(
        db,
        1,
        channel,
        [document],
        "example:" + channel,
        profile,
        notice,
      );
    const base = "http://127.0.0.1:" + server.address().port;
    const call = (route, data, token) =>
      fetch(base + "/bridge/" + route, {
        method: "POST",
        headers: {
          Authorization: "Bearer " + token,
          "Content-Type": "application/json",
        },
        body: JSON.stringify(data),
      });
    const { messages } = await (await call("poll", {}, cfg.bridgeToken)).json();
    assert.equal(messages[0].attachment, "notes.docx");
    assert.equal(
      (await call("attachment", { id: messages[0].id }, "wrong")).status,
      403,
    );
    const res = await call(
      "attachment",
      { id: messages[0].id },
      cfg.bridgeToken,
    );
    assert.equal(res.headers.get("Content-Type"), document.mime);
    assert.deepEqual(Buffer.from(await res.arrayBuffer()), input);
    db.prepare("INSERT OR REPLACE INTO meta VALUES('wa-inbound',?)").run(
      String(Date.now()),
    );
    const wa = db
      .prepare("SELECT * FROM outbox WHERE channel='whatsapp'")
      .get();
    await carrier(db, profile, client).deliver(wa);
    const link = wa.text.split("\n")[1];
    assert.deepEqual(sends[0].mediaUrl, [link]);
    assert.equal(
      db
        .prepare("SELECT text FROM outbox WHERE channel='sms'")
        .get()
        .text.split("\n")[1],
      link,
    );
  } finally {
    server.close();
    db.close();
  }
});

test("a WhatsApp file answers a question without numbered receipts", async () => {
  const db = journal(":memory:");
  try {
    receive(db, {id: "job", channel: "whatsapp", text: "Review my résumé"});
    db.exec("UPDATE tasks SET state='working',session='jobs',turn='first'");
    const pending = {action: "ask_human", approval_id: "q1", question: "Which résumé should I use?"};
    let answer;
    const api = async (route, data) => {
      if (route.includes("/events?")) return {events: [], live: {pending_approval: pending}};
      if (route.endsWith("/upload")) return {path: "inputs/resume.pdf"};
      if (route.endsWith("/questions/q1")) { answer = data.answer; return {}; }
      throw Error("Unexpected request " + route);
    };
    await advance(db, db.prepare("SELECT * FROM tasks").get(), api);
    assert.equal(db.prepare("SELECT text FROM outbox WHERE id LIKE 'decision:%'").get().text, pending.question);
    receive(db, {id: "file-answer", channel: "whatsapp", text: "", document: {
      name: "resume.pdf", mime: "application/pdf", bytes: Buffer.from("%PDF-1.7")
    }});
    worker(db, api)();
    await until(() => db.prepare("SELECT state FROM commands").get()?.state === "done");
    assert.match(answer, /inputs\/resume\.pdf/);
    assert.equal(db.prepare("SELECT count(*) AS n FROM outbox WHERE id LIKE 'applied:%' OR id='ack:file-answer'").get().n, 0);
  } finally { db.close(); }
});

test("a WhatsApp attachment arriving as a turn ends continues in the same chat", async () => {
  const db = journal(":memory:");
  try {
    receive(db, {id:"start",channel:"whatsapp",text:"Review the document"});
    db.exec("UPDATE tasks SET state='working',session='review',turn='first'");
    receive(db, {id:"new-file",channel:"whatsapp",text:"Use this version",document:{
      name:"revision.pdf",mime:"application/pdf",bytes:Buffer.from("revision")
    }});
    worker(db, async () => ({events:[{kind:"done",payload:{status:"success",message:"Ready."}}]}))();
    const next = await until(() => db.prepare("SELECT * FROM tasks WHERE id=2").get());
    assert.equal(next.session,"review");
    assert.equal(next.text,"Use this version");
    assert.equal(db.prepare("SELECT task FROM incoming_files").get().task,next.id);
  } finally { db.close(); }
});

test("explicit phone workspace commands start fresh, bind the native target and choose the image provider", async () => {
  const db = journal(":memory:");
  try {
    db.prepare("INSERT INTO tasks(request,text,channel,session,state) VALUES('other','Earlier task','imessage','earlier','working')").run();
    for (const [command, mode] of [["/vm inspect issue #42", "machine"], ["Use the VM to inspect issue #42", "machine"], ["/image gemini a leaf","gemini"], ["/image openai a leaf","openai-images"]]) {
      const id = "linq:" + command;
      receive(db, { id, channel: "imessage", text: command });
      const task = db.prepare("SELECT * FROM tasks WHERE text=?").get(command);
      assert.equal(task.session, null);
      let admitted;
      const api = async (route, data) => {
        if (route === "/api/sessions") return {session_id:mode};
        if (route.includes("/requests/")) throw Object.assign(Error(),{status:404});
        if (route === "/api/media-providers") return {providers:{image:[{id:mode,ready:true}]}};
        if (route === "/api/chat/stream") { admitted=data; return {turn_id:"turn"}; }
        if (route.includes("/events?")) return {events:[],next_after:0};
        return {};
      };
      await advance(db,task,api);
      if (mode === "machine") {
        assert.equal(admitted.execution_target,mode);
        assert.equal(admitted.machine_active,true);
        assert.equal(admitted.message,"inspect issue #42");
      } else {
        assert.equal(admitted.capability_preferences.image_generation, mode);
        assert.ok(admitted.message.includes(mode));
      }
    }
  } finally { db.close(); }
});

test("a standalone iMessage movie starts one turn with the owner's original bytes",()=>{
  const db=journal(":memory:");
  try {
    const clip={name:"camera.MOV",mime:"video/quicktime",bytes:Buffer.from("pinned media fixture")};
    const message={id:"linq:movie-1",channel:"imessage",text:"",document:clip,documents:[clip]};
    receive(db,message);receive(db,message);
    const [task]=db.prepare("SELECT id,text FROM tasks").all();
    assert.match(task.text,/attached media/);
    const files=db.prepare("SELECT task,bytes FROM incoming_files").all();
    assert.equal(files.length,1);assert.equal(files[0].task,task.id);
    assert.deepEqual(Buffer.from(files[0].bytes),clip.bytes);
  }finally{db.close();}
});

test("a linked WhatsApp video and its follow-up use the same workspace as the web UI", async () => {
  const db = journal(":memory:");
  try {
    const cfg = {channelModels:["old-model"], messagingWorkspace:{mediaModel:"vision"}};
    const requests = [];
    const workspace = async (route, data) => {
      if (route === "/api/sessions") return {session_id:"workspace-chat"};
      if (route.includes("/requests/")) throw Object.assign(Error(), {status:404});
      if (route.endsWith("/upload")) return {path:"inputs/clip.mp4"};
      if (route === "/api/chat/stream") {
        requests.push(data);
        return {turn_id:"workspace-turn-" + requests.length};
      }
      if (route.includes("/events?")) return {events:[{kind:"done",payload:{status:"success",message:"Ready."}}]};
      return {};
    };
    const oldBackend = async () => { throw Error("Unexpected old backend"); };
    const start = () => worker(db,oldBackend,null,cfg,undefined,workspace)();
    receive(db,{id:"wa-self:video",channel:"whatsapp",text:"",document:{
      name:"clip.mp4",mime:"video/mp4",bytes:Buffer.from("video fixture"),
    }});
    start();
    await until(() => db.prepare("SELECT 1 FROM outbox WHERE id='result:1'").get());
    assert.equal(requests[0].model,"vision");
    assert.match(requests[0].message,/attached media/);
    assert.deepEqual(requests[0].attachments,["inputs/clip.mp4"]);
    receive(db,{id:"wa-self:next",channel:"whatsapp",text:"What color was it?"});
    start();
    await until(() => db.prepare("SELECT 1 FROM outbox WHERE id='result:2'").get());
    assert.equal(requests[1].session_id,requests[0].session_id);
    assert.equal(requests[1].model,undefined);
    assert.deepEqual(db.prepare("SELECT host FROM task_routes ORDER BY task").all().map(r=>r.host),["workspace","workspace"]);
  } finally { db.close(); }
});

test("an old approval stays pending during follow-ups and image requests in a newer conversation", () => {
  const db = journal(":memory:");
  try {
    const insert = db.prepare("INSERT INTO tasks(request,text,channel,session,state,decision) VALUES(?,?,'whatsapp',?,?,?)");
    insert.run("older","Open a website","old-chat","waiting",JSON.stringify({action:"browser_fill",approval_id:"old"}));
    insert.run("clip","Describe this clip","video-chat","success",null);
    for (const [id,text] of [["next","What color was the drink?"],["image","/image openai illustrate what we discussed"]]) {
      receive(db,{id:"wa-self:"+id,channel:"whatsapp",text});
      const task=db.prepare("SELECT id,session FROM tasks ORDER BY id DESC LIMIT 1").get();
      assert.equal(task.session,"video-chat");
      db.prepare("UPDATE tasks SET state='success' WHERE id=?").run(task.id);
    }
    assert.equal(db.prepare("SELECT state FROM tasks WHERE request='older'").get().state,"waiting");
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n,0);
  } finally { db.close(); }
});

test("iMessage keeps a reservation approval, numeric choice, and quoted answer on the same task", () => {
  assert.equal(approvalQuestion("browser_click", "browser_click on https://www.tbdine.com/book/restaurant/orto using observed control 7:30 PM \ue900"), "Shall I select 7:30 PM for your table?");
  const db = journal(":memory:");
  initActions(db);
  try {
    const say = (id, text, quotedReceipt) => receive(db, {id: "linq:" + id, channel: "imessage", text, quotedReceipt});
    const detail = "Navigate the selected tab from https://www.google.com/sorry/index to https://example.test? Unsaved entries may be lost.";
    for (const [id, action, description] of [[47,"browser_click","browser_click on https://example.test/ using observed control Reservations"],[52,"browser_navigate",detail]]) {
      db.prepare("INSERT INTO tasks(id,request,text,channel,state,session,turn,decision) VALUES(?,?,?,'imessage','waiting','session',?,?)")
        .run(id, "request-" + id, "Book the reservation", "turn-" + id, JSON.stringify({action, detail:description, approval_id:"private-" + id}));
    }
    assert.match(say("first", "Approve"), /Which step.*\nFirst — Can I open/s);
    assert.match(say("choose", "the first one"), /discard anything typed/);
    const prompt = db.prepare("SELECT id,text FROM outbox WHERE id LIKE 'decision:52:private-52:confirm-%'").get();
    assert.doesNotMatch(prompt.text, /private-52|sorry\/index|#52/);
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n, 0);
    db.prepare("UPDATE outbox SET receipt='receipt-52',state='delivered' WHERE id=?").run(prompt.id);
    say("approve", "Yes", "receipt-52");
    say("approve", "Yes", "receipt-52");
    assert.deepEqual({...db.prepare("SELECT task,kind FROM commands").get()}, {task:52,kind:"approval"});
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n, 1);
    assert.match(say("repeat", "Book the reservation man"), /Which step/);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n, 2);
    db.exec("UPDATE tasks SET decision=NULL,state='success' WHERE id=52");
    assert.match(say("stale-choice","52"), /step has changed/);
    assert.match(say("stale-quote","approve","receipt-52"), /expired/);
    assert.equal(db.prepare("SELECT count(*) n FROM commands").get().n, 1);
  } finally { db.close(); }
});

for (const channel of ["imessage","whatsapp"]) test(channel+" keeps the table, menu, budget and time in one booking", () => {
  const db = journal(":memory:");
  initActions(db);
  const prefix = channel === "imessage" ? "linq:" : "wa-self:";
  const say = (id,text) => receive(db,{id:prefix+id,channel,text});
  try {
    say("start","Can you make a reservation for four tonight?");
    const pending = {action:"browser_click",approval_id:"slot",detail:"browser_click on https://www.tbdine.com/book/restaurant/orto using observed control 7:30 PM"};
    db.prepare("UPDATE tasks SET session='original',turn='booking',state='waiting',decision=? WHERE id=1").run(JSON.stringify(pending));
    for (const [i,q] of ["Do they have veg options?","What are the prices like, is it under budget?","120","What’s the rating for the restaurant?"].entries()) {
      say("side"+i,q);
      db.prepare("UPDATE tasks SET state='success',session='research' WHERE text=?").run(q);
    }
    assert.equal(db.prepare("SELECT count(*) n FROM reservation_questions WHERE reservation=1").get().n,4);
    assert.equal(db.prepare("SELECT task FROM commands WHERE kind='steer'").get().task,1);
    for (const [i,q] of ["Book it","Just book at 7:30 and confirm"].entries()) assert.match(say("book"+i,q), /7:30 PM/);
    assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,5);
    assert.equal(db.prepare("SELECT count(*) n FROM commands WHERE kind='approval'").get().n,0);
  } finally { db.close(); }
});

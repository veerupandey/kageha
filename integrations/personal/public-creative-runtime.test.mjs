import assert from "node:assert/strict";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, notice, receive, requestId } from "./assistant.mjs";
import { configureContinuity, linkTopicTurn, linkWork } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance } from "./runtime.mjs";
import { recordTopic } from "./topic-routing.mjs";

const brief = "Launch team of creative workers headed by creative director and then hand off to imagineers team to create 5 slide carousel slides for Kageha Matcha \nKageha.ca\nuse classic ceremonial matcha or as scene requires";
const sender = "+16045550109";
const session = "carousel-session";
const turn = "carousel-turn";
const cfg = {
  ownerPhone: sender,
  hosted: { origin: "https://desk.example.test", instance: "http://127.0.0.1:9", token: "test-token-never-used".repeat(2) },
};
const homepage = "https://kageha.ca/";
const signature = "https://kageha.ca/products/signature-ceremonial-matcha";
const classic = "https://kageha.ca/products/classic-ceremonial-matcha";
const revision = "Slides you have create are so basics, you can create Gen Z focus multi color images man \nResearchers -> idea s -> creative team -> imagineer -> create";
const scripted = url => `Run browser script on ${url}`;
const closeDetail = `Close the browser tab 'Best Japanese Matcha in Canada | Kageha' at ${signature}? Unsaved entries may be lost.`;

function noPendingErrands(t) {
  t.mock.method(globalThis,"fetch",async (url,options)=>{
    assert.equal(String(url),cfg.hosted.instance+"/desk");
    assert.deepEqual(JSON.parse(options.body),{op:"list"});
    return Response.json({errands:[]});
  });
}

function fixture(t) {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db, "imessage");
  receive(db, { id: "linq:creative", channel: "imessage", text: brief });
  const request = requestId("linq:creative");
  const task = () => db.prepare("SELECT * FROM tasks WHERE request=?").get(request);
  const approvals = () => db.prepare("SELECT id,text FROM outbox WHERE id LIKE 'decision:%' ORDER BY rowid").all();
  return { db, task, request, approvals };
}

test("the matcha carousel stays creative and quietly declines only exact public browser actions", async t => {
  const { db, task, request, approvals } = fixture(t);
  const decision = (approval_id, action, detail, turn_id = turn) => ({ approval_id, action, detail, turn_id, session_id: session });
  const pages = [
    decision("child-product", "browser_script", scripted(signature), "child-research-turn"),
    decision("parent-home", "browser_script", scripted(homepage)),
    decision("child-close", "browser_close", closeDetail, "child-creative-turn"),
    decision("child-home", "browser_script", scripted(homepage), "child-image-turn"),
    decision("account-form", "browser_click", "browser_click on https://kageha.ca/account using observed control Submit"),
  ];
  const refs = Array.from({ length: 5 }, (_, index) => `artifacts/slide-0${index + 1}.png`);
  const result = refs.map((ref, index) => `[Slide ${index + 1}](${ref})`).join("\n");
  let admitted;
  let finished = false;
  let next = 0;
  const declines = [];
  const steers = [];
  const api = async (route, body) => {
    if (route === "/api/sessions") return { session_id: session };
    if (route.includes("/requests/")) throw Object.assign(Error("New turn"), { status: 404 });
    if (route === "/api/permissions") {
      assert.deepEqual(body, { session_id: session, profile: "ask" });
      return {};
    }
    if (route === "/api/chat/stream") {
      assert.equal(admitted, undefined);
      admitted = body;
      return { turn_id: turn };
    }
    if (route === "/api/chat/steer") {
      steers.push(body);
      return {};
    }
    if (route === "/api/approvals") {
      assert.deepEqual(body, { approval_id: pages[next]?.approval_id, approved: false, scope: "once" });
      declines.push(body.approval_id);
      next++;
      return {};
    }
    if (route.startsWith(`/api/sessions/${session}/events?turn_id=${turn}&`)) {
      if (finished) return { events: [{ kind: "done", payload: { status: "success", message: result, turn_artifacts: refs } }], next_after: 18 };
      return { events: [], next_after: next + 1, live: { pending_approval: pages[next] } };
    }
    assert.fail(`Unexpected native route ${route}`);
  };
  api.file = async route => {
    const ref = route.slice(`/api/sessions/${session}/files/`.length);
    assert.ok(refs.includes(ref));
    return Buffer.from(`Frozen test slide bytes for ${ref}`);
  };

  for (let index = 0; index < 4; index++) {
    await advance(db, task(), api, assert.fail, cfg);
    assert.equal(task().state, "working");
    assert.equal(task().decision, null);
    assert.deepEqual(approvals(), []);
    assert.equal(declines.length, index + 1);
  }
  assert.ok(admitted.message.startsWith(brief));
  assert.match(admitted.message, /Read https:\/\/kageha\.ca\/ with web_fetch/);
  assert.match(admitted.message, /find the exact official product page/);
  assert.match(admitted.message, /same source and tool guidance to your workers/);
  assert.match(admitted.message, /verified facts to the image team/);
  assert.notEqual(admitted.personal_context?.read_only_research, true);
  assert.equal(steers.length, 4);
  assert.ok(steers.every(({ session_id, turn_id, message_id, message }) =>
    session_id === session && turn_id === turn && message_id === `public-creative-read:${request}` &&
    message.includes(`Read ${homepage} with web_fetch`)));
  assert.deepEqual(declines, pages.slice(0, 4).map(({ approval_id }) => approval_id));

  await advance(db, task(), api, assert.fail, cfg);
  assert.equal(task().state, "waiting");
  assert.equal(JSON.parse(task().decision).approval_id, "account-form");
  assert.deepEqual(approvals().map(({ id }) => id), [`decision:${task().id}:account-form`]);
  assert.equal(declines.length, 4);

  // The gateway sees a native completion after the independently reviewed action.
  finished = true;
  await advance(db, task(), api, assert.fail, cfg);
  assert.equal(task().state, "success");
  assert.equal(task().decision, null);
  assert.deepEqual(db.prepare("SELECT file FROM result_delivery ORDER BY rowid").all().map(({ file }) => file),
    refs.map(ref => `${task().id}:${ref}`));
});

test("a quoted answer to a closed carousel browser step reports its context without enqueueing approval", async t => {
  const { db, task } = fixture(t);
  db.prepare("UPDATE tasks SET state='success',session=?,turn=? WHERE id=?").run(session, turn, task().id);
  const decision = `decision:${task().id}:old-browser`;
  const receipt = "delivered-old-browser";
  notice(db, decision, "imessage", `May I do this?\n${closeDetail}\nReply yes or no.`);
  db.prepare("UPDATE outbox SET state='delivered',receipt=? WHERE id=?").run(receipt, decision);
  const desk = hostedDesk(db, cfg, () => assert.fail("Closed approval replies must stay in the gateway"), null,
    input => receive(db, { ...input, connectionOrigin: cfg.hosted.origin }));
  const answer = { id: "quote-old-browser", sender, text: "Yes", reply: receipt, files: [] };
  const first = await desk.inbox(answer);
  assert.match(first.reply, /browser step is closed.*carousel stays in this conversation/i);
  assert.deepEqual(await desk.inbox(answer), first);
  assert.equal(db.prepare("SELECT count(*) AS count FROM commands").get().count, 0);
  assert.equal(db.prepare("SELECT count(*) AS count FROM tasks").get().count, 1);
});

test("a fresh bare Yes to the delivered closed public browser step stays with its carousel", async t => {
  noPendingErrands(t);
  const { db, task } = fixture(t);
  const scene = task().id;
  db.prepare("UPDATE tasks SET state='success',session=?,turn=? WHERE id=?").run(session, turn, scene);
  const pending = { action: "browser_click", approval_id: "distinct-action", detail: "browser_click on https://kageha.ca/ using observed control Publish" };
  const other = Number(db.prepare(`INSERT INTO tasks(request,text,channel,session,turn,state,decision)
    VALUES(?,'Review a separate publication','imessage','publishing-session','publishing-turn','waiting',?)`)
    .run(requestId("linq:other-publication"), JSON.stringify(pending)).lastInsertRowid);
  const desk = hostedDesk(db, cfg, () => assert.fail("Only the gateway journal is needed for an approval reply"), null,
    input => receive(db, { ...input, connectionOrigin: cfg.hosted.origin }));
  const now = Date.now();
  const deliver = (key, suffix, text, at) => {
    notice(db, key, "imessage", text);
    desk.messageReceipt({ id: key, receipt: `delivered-${suffix}`, state: "delivered" });
    db.prepare("UPDATE phone_delivery_times SET delivered=? WHERE id=?").run(at, key);
  };
  const send = id => ({ id, sender, text: "Yes", sentAt: new Date(now).toISOString(), files: [] });

  deliver(`decision:${scene}:old-script`, "old-script", `May I do this?\n${scripted(signature)}\nReply yes or no.`, now - 200);
  const first = await desk.inbox(send("bare-stale"));
  assert.match(first.reply, /browser step is closed.*carousel stays in this conversation/i);
  assert.deepEqual(await desk.inbox(send("bare-stale")), first);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n, 0);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n, 2);
  assert.equal(db.prepare("SELECT decision FROM tasks WHERE id=?").get(other).decision, JSON.stringify(pending));

  deliver("ack:linq:bare-stale", "closed-browser-status", first.reply, now - 150);
  const acknowledged = await desk.inbox(send("bare-stale-again"));
  assert.deepEqual(acknowledged, first);
  assert.deepEqual(await desk.inbox(send("bare-stale-again")), acknowledged);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n, 2);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n, 0);
  assert.equal(db.prepare("SELECT 1 FROM outbox WHERE id='ack:linq:bare-stale-again'").get(), undefined);

  const next = await desk.inbox(send("bare-stale-once-more"));
  assert.deepEqual(next,first);
  assert.deepEqual(await desk.inbox(send("bare-stale-once-more")),next);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,2);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
  assert.equal(db.prepare("SELECT 1 FROM outbox WHERE id='ack:linq:bare-stale-once-more'").get(),undefined);

  deliver(`decision:${other}:${pending.approval_id}`, "distinct-action", `May I do this?\n${pending.detail}\nReply yes or no.`, now - 100);
  await desk.inbox(send("bare-exact-current"));
  const commands = db.prepare("SELECT task,kind,decision,text FROM commands").all();
  assert.equal(commands.length, 1);
  assert.equal(commands[0].task, other);
  assert.equal(commands[0].kind, "approval");
  assert.equal(JSON.parse(commands[0].decision).approval_id, pending.approval_id);
  assert.match(commands[0].text, /^approve /i);
});

test("a Yes quoted to the original owner request needs a delivered and closed public browser step", async t => {
  for (const [label,action,closed] of [
    ["completed public read",scripted(signature),true],
    ["different origin",scripted("https://other.ca/products/tea"),false],
  ]) await t.test(label,async t=>{
    const {db,task,request} = fixture(t);
    db.prepare("UPDATE tasks SET state='success',session=?,turn=? WHERE id=?").run(session,turn,task().id);
    const desk = hostedDesk(db,cfg,()=>assert.fail("This confirmation stays in the gateway"),null,
      input=>receive(db,{...input,connectionOrigin:cfg.hosted.origin}));
    db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run("creative",request);
    const key = `decision:${task().id}:old-step`;
    notice(db,key,"imessage",`May I do this?\n${action}\nReply yes or no.`);
    desk.messageReceipt({id:key,receipt:"delivered-original-step",state:"delivered"});
    const input = {id:"quoted-owner",sender,text:"Yes",reply:"creative",files:[]};
    const response = await desk.inbox(input);
    assert.equal(/browser step is closed.*carousel stays in this conversation/i.test(response.reply),closed);
    assert.deepEqual(await desk.inbox(input),response);
    assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
    if (closed) assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n,1);
  });
});

test("an intervening authenticated owner message ends a chain of closed-browser acknowledgements", async t=>{
  noPendingErrands(t);
  const {db,task} = fixture(t);
  db.prepare("UPDATE tasks SET state='success',session=?,turn=? WHERE id=?").run(session,turn,task().id);
  const desk = hostedDesk(db,cfg,()=>assert.fail("Only the gateway is needed"),null,
    input=>receive(db,{...input,connectionOrigin:cfg.hosted.origin}));
  const key = `decision:${task().id}:old-step`, now = Date.now();
  notice(db,key,"imessage",`May I do this?\n${scripted(signature)}\nReply yes or no.`);
  desk.messageReceipt({id:key,receipt:"delivered-old-step",state:"delivered"});
  db.prepare("UPDATE phone_delivery_times SET delivered=? WHERE id=?").run(now-200,key);
  const send = (id,reply) => desk.inbox({id,sender,text:"Yes",reply,sentAt:new Date(now).toISOString(),files:[]});
  const closed = await send("quoted-step","delivered-old-step");
  assert.match(closed.reply,/browser step is closed/i);
  desk.messageReceipt({id:"ack:linq:quoted-step",receipt:"delivered-closed-status",state:"delivered"});
  db.prepare("UPDATE phone_delivery_times SET delivered=? WHERE id=?").run(now-150,"ack:linq:quoted-step");
  assert.deepEqual(await send("quiet-reply"),closed);
  db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run("new-topic",requestId("linq:new-topic"));
  db.prepare("INSERT INTO inbox VALUES(?,'imessage',?,?)")
    .run("linq:new-topic","Let’s switch to my notes.","I’ll check your notes.");
  assert.doesNotMatch((await send("after-new-topic")).reply,/browser step is closed/i);
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n,0);
});

test("Go quoted to an obsolete public browser receipt reports its carousel status without authorizing anything", async t => {
  const { db, task } = fixture(t);
  const active = { action: "browser_script", approval_id: "active-script", detail: scripted(signature) };
  db.prepare("UPDATE tasks SET state='waiting',session=?,turn=?,decision=? WHERE id=?")
    .run(session, turn, JSON.stringify(active), task().id);
  const desk = hostedDesk(db, cfg, () => assert.fail("A receipt status needs no native access"), null,
    input => receive(db, { ...input, connectionOrigin: cfg.hosted.origin }));
  const quoted = (suffix, detail) => {
    const key = `decision:${task().id}:${suffix}`;
    const receipt = `delivered-${suffix}`;
    notice(db, key, "imessage", `May I do this?\n${detail}\nReply yes or no.`);
    desk.messageReceipt({ id: key, receipt, state: "delivered" });
    return { id: `go-${suffix}`, sender, text: "Go", reply: receipt, files: [] };
  };

  for (const [id, detail] of [["obsolete-script", scripted(signature)], ["obsolete-close", closeDetail]]) {
    const answer = quoted(id, detail);
    const result = await desk.inbox(answer);
    assert.match(result.reply, /browser step is closed.*carousel stays in this conversation/i);
    assert.deepEqual(await desk.inbox(answer), result);
  }

  for (const [id, detail] of [["unrelated-script", scripted("https://different-store.ca/products/tea")],
    [active.approval_id, active.detail]]) {
    const { reply } = await desk.inbox(quoted(id, detail));
    assert.equal(reply, "Which plan should I continue?");
  }
  assert.equal(db.prepare("SELECT count(*) AS n FROM commands").get().n, 0);
  assert.equal(db.prepare("SELECT count(*) AS n FROM tasks").get().n, 1);
  assert.equal(task().state, "waiting");
  assert.equal(task().decision, JSON.stringify(active));
});

function inheritedFixture(t) {
  const db = journal(":memory:");
  t.after(() => db.close());
  initActions(db);
  configureContinuity(db, "imessage");
  const desk = hostedDesk(db, cfg, () => assert.fail("The evidence fixture must stay local"));

  function seed(key, text, { work, nativeSession = session, owner = true, ownerText = text, result,
    sent = "delivered", carrierReceipt = true, focus = false } = {}) {
    const request = requestId(`linq:${key}`);
    const id = Number(db.prepare("INSERT INTO tasks(request,text,channel,session,turn,state) VALUES(?,?,'imessage',?,?,?)")
      .run(request, text, nativeSession, result ? `finished-${key}` : null, result ? "success" : "queued").lastInsertRowid);
    if (work) linkTopicTurn(db, id, work, text);
    else linkWork(db, id, "Matcha carousel");
    if (owner) {
      db.prepare("INSERT INTO hosted_inbound(id,request) VALUES(?,?)").run(key, request);
      db.prepare("INSERT INTO inbox(id,channel,text,reply) VALUES(?,'imessage',?,'')").run(`linq:${key}`, ownerText);
    }
    if (result) {
      db.prepare("UPDATE tasks SET progress=? WHERE id=?").run(result, id);
      notice(db, `result:${id}`, "imessage", result);
      if (carrierReceipt) desk.messageReceipt({ id: `result:${id}`, receipt: `receipt-${key}`, state: sent });
      else db.prepare("UPDATE outbox SET state=?,receipt=? WHERE id=?").run(sent, `receipt-${key}`, `result:${id}`);
    }
    if (focus) recordTopic(db, { id: `focus-${key}`, channel: "imessage" }, id, work ?? id,
      { label: "Matcha carousel", reason: "named" }, nativeSession);
    return id;
  }

  async function start(id, decisions = [], nativeSession = session) {
    const task = () => db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
    const approved = [];
    let step = 0;
    let admitted;
    const api = async (route, body) => {
      if (route.includes("/requests/")) throw Object.assign(Error("New turn"), { status: 404 });
      if (route === "/api/permissions") return {};
      if (route === "/api/chat/stream") {
        admitted = body;
        return { turn_id: turn };
      }
      if (route === "/api/chat/steer") return {};
      if (route === "/api/approvals") {
        assert.deepEqual(body, { approval_id: decisions[step]?.approval_id, approved: false, scope: "once" });
        approved.push(body);
        return {};
      }
      if (route.startsWith(`/api/sessions/${nativeSession}/events?turn_id=${turn}&`)) {
        return { events: [], live: { pending_approval: decisions[step] }, next_after: step + 1 };
      }
      assert.fail(`Unexpected native route ${route}`);
    };
    const advanceStep = async () => {
      await advance(db, task(), api, assert.fail, cfg);
      step++;
    };
    await advanceStep();
    return { admitted, task, approved, advanceStep };
  }
  return { db, seed, start };
}

const priorResult = "Here are the approved matcha carousel slides.";
const publicGuidance = /Read https:\/\/[^\n]+ with web_fetch/;

test("the exact source in a current carousel brief takes precedence over any prior source", async t => {
  const { seed, start } = inheritedFixture(t);
  const project = seed("older", brief, { result: priorResult, focus: true });
  const current = seed("current", `Update these slides using the official product page ${classic}`, { work: project });
  const pending = { approval_id: "sibling-product", action: "browser_script", detail: scripted(signature), session_id: session, turn_id: turn };
  const { admitted, task, approved } = await start(current, [pending]);
  assert.ok(admitted.message.includes(`Read ${classic} with web_fetch`));
  assert.ok(!admitted.message.includes(`Read ${homepage} with web_fetch`));
  assert.equal(task().state, "waiting");
  assert.equal(JSON.parse(task().decision).approval_id, pending.approval_id);
  assert.deepEqual(approved, []);
});

test("a visual revision inherits the latest authenticated delivered brief and keeps native review scoped", async t => {
  const { db, seed, start } = inheritedFixture(t);
  const project = seed("older", `Create the carousel. Use the product source ${classic}`, { result: priorResult, focus: true });
  seed("newest", brief, { work: project, result: priorResult });
  const current = seed("creative-revision", revision, { work: project });
  const pending = [
    { approval_id: "ok-script", action: "browser_script", detail: scripted(signature), session_id: session, turn_id: "child-research" },
    { approval_id: "ok-close", action: "browser_close", detail: closeDetail, session_id: session, turn_id: "child-images" },
    { approval_id: "other-origin", action: "browser_script", detail: scripted("https://some-store.ca/products/tea"), session_id: session, turn_id: turn },
    { approval_id: "other-session", action: "browser_close", detail: closeDetail, session_id: "different-session", turn_id: "other-turn" },
    { approval_id: "publish", action: "browser_click", detail: "browser_click on https://kageha.ca/ using observed control Publish", session_id: session, turn_id: turn },
  ];
  const { admitted, task, approved, advanceStep } = await start(current, pending);
  assert.ok(admitted.message.includes(`Read ${homepage} with web_fetch`));
  assert.ok(!admitted.message.includes(`Read ${classic} with web_fetch`));
  assert.notEqual(admitted.personal_context?.read_only_research, true);
  assert.equal(task().state, "working");
  await advanceStep();
  assert.deepEqual(approved.map(item => item.approval_id), ["ok-script", "ok-close"]);
  for (const id of ["other-origin", "other-session", "publish"]) {
    await advanceStep();
    assert.equal(task().state, "waiting");
    assert.equal(JSON.parse(task().decision).approval_id, id);
  }
  assert.equal(approved.length, 2);
  assert.equal(db.prepare("SELECT count(*) AS n FROM instagram_requests").get().n, 0);
});

test("public creative reference inheritance stops at untrusted, unrelated or contrary evidence", async t => {
  for (const scenario of ["assistant link only", "task link absent from owner text", "missing carrier owner", "not delivered",
    "unregistered carrier receipt", "another work", "another session", "new signed rejection", "new undelivered signed rejection",
    "explicit competing private source", "explicit publish"])
    await t.test(scenario, async t => {
      const { seed, start } = inheritedFixture(t);
      const project = seed("project", "Plan some carousel colors.", { result: priorResult, focus: true });
      let followup = revision;
      const add = (text, options = {}) => seed(`history-${scenario}`, text, { work: project, result: priorResult, ...options });
      switch (scenario) {
        case "assistant link only": add("Create the carousel.", { result: `The product source is ${homepage}` }); break;
        case "task link absent from owner text": add(brief, { ownerText: "Create the carousel." }); break;
        case "missing carrier owner": add(brief, { owner: false }); break;
        case "not delivered": add(brief, { sent: "sent" }); break;
        case "unregistered carrier receipt": add(brief, { carrierReceipt: false }); break;
        case "another work": add(brief, { work: null }); break;
        case "another session": add(brief, { nativeSession: "different-session" }); break;
        case "new signed rejection":
          add(brief);
          seed("source-rejection", "Do not use Kageha.ca. Use our uploaded photos for this carousel.", { work: project, result: "I’ll use your uploaded photos." });
          break;
        case "new undelivered signed rejection":
          add(brief);
          seed("source-rejection", "Do not use Kageha.ca. Use our uploaded photos for this carousel.", { work: project });
          break;
        case "explicit competing private source":
          add(brief);
          followup = "Redo these slides using https://team.example.test/project/images instead.";
          break;
        case "explicit publish":
          add(brief);
          followup = "Redo these slides. Publish the carousel to Instagram.";
          break;
      }
      const current = seed("revision", followup, { work: project });
      const { admitted, task, approved } = await start(current,
        [{ approval_id: "unchanged-policy", action: "browser_script", detail: scripted(signature), session_id: session, turn_id: turn }]);
      assert.doesNotMatch(admitted.message, publicGuidance);
      assert.equal(task().state, "waiting");
      assert.equal(JSON.parse(task().decision).approval_id, "unchanged-policy");
      assert.deepEqual(approved, []);
    });
});

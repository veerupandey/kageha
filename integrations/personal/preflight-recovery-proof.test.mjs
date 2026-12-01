import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as pause } from "node:timers/promises";
import { initActions } from "./actions.mjs";
import { journal, receive } from "./assistant.mjs";
import { configureContinuity, workRun } from "./continuity.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance, worker } from "./runtime.mjs";

const settings = {ownerPhone:"owner",hosted:{origin:"https://desk.example",instance:"http://127.0.0.1:1",
  token:"fixture-hosted-token-with-adequate-length"}};

async function until(check) {
  for (let index=0; index<100; index++) {
    const result = check();
    if (result) return result;
    await pause(5);
  }
  assert.fail("Recovery did not queue the saved request");
}

const complete = (message,sequence) =>
  ({kind:"done",sequence,payload:{status:"success",message}});

function connectorRead({connector,account=connector,cached=false}) {
  const gmail = connector === "gmail";
  return {kind:"tool_card",turn_id:"recovery",sequence:1,tool_card:{name:"integration_read",status:"done",cached,
    personal_connector_read:{connector,account,key:"a".repeat(64)},
    ...(gmail && {connectorOutcome:{connector,state:"ok",operation:"search",...(account!==connector && {account})}}),
    result_preview:JSON.stringify(gmail ? {status:"ok",account,data:{messages:[]}} : connector === "google-drive"
      ? {kind:"drive#fileList",files:[]} : {kind:"calendar#events",items:[]})}};
}

test("reconnecting a preflight-blocked request requires a fresh matching read, across event pages and restart",async t=>{
  const cases = [
    ["gmail","missing",false],
    ["gmail","wrong account",false],
    ["gmail","wrong turn",false],
    ["gmail","missing turn",false],
    ["gmail","cached",false],
    ["gmail","missing",true],
    ["gmail","fresh",true],
    ["google-calendar","missing",false],
    ["google-calendar","fresh",false],
    ["google-drive","missing",false],
    ["google-drive","fresh",false],
    ["google-drive","fresh",true],
  ];
  for (const [connector,receipt,mixed] of cases) {
    await t.test(`${connector}, ${receipt}${mixed ? ", with independent work" : ""}`,async()=>{
      const directory = mkdtempSync(join(tmpdir(),"personal-preflight-proof-"));
      const file = join(directory,"journal.sqlite");
      let db;
      const open = () => {
        db = journal(file);
        initActions(db);
        configureContinuity(db,"imessage");
      };
      const reconnect = connector === "gmail" ? "Search Gmail for the exact Project Atlas fixture phrase"
        : connector === "google-drive" ? "List Google Drive filenames beginning with the fixture prefix"
          : "Check Google Calendar for fixture appointments tomorrow";
      const text = reconnect+(mixed ? " and separately convert 90 minutes to hours." : ".");
      const wrongAccount = connector+"-"+"b".repeat(32);
      let ready = false;
      const starts = [];
      const api = async (route,payload) => {
        if (route === `/api/integrations/${connector}`) return {configured:true,connected:ready,needs_verification:!ready};
        if (route === "/api/sessions") return {session_id:"original-native-session"};
        if (route === "/api/permissions") return {};
        if (route.includes("/requests/")) throw Object.assign(Error("No receipt"),{status:404});
        if (route === "/api/chat/stream" || route === "/api/chat/connector-recovery") {
          starts.push({route,...payload});
          return {turn_id:route.endsWith("/stream") ? "independent" : "recovery"};
        }
        if (route.includes("turn_id=independent"))
          return {events:[complete("90 minutes is 1.5 hours.",1)],next_after:1};
        if (route.includes("turn_id=recovery")) {
          if (receipt !== "missing" && route.includes("after_sequence=0")) {
            const card = connectorRead({connector,account:receipt === "wrong account" ? wrongAccount : connector,cached:receipt === "cached"});
            if (receipt === "wrong turn") card.turn_id = "earlier-native-turn";
            if (receipt === "missing turn") delete card.turn_id;
            return {events:[card],next_after:1};
          }
          return {events:[complete("I checked the saved source and found no matches.",2)],next_after:2};
        }
        assert.fail(route);
      };
      const task = id=>db.prepare("SELECT * FROM tasks WHERE id=?").get(id);
      const wait = id=>db.prepare("SELECT * FROM personal_connection_waits WHERE task=?").get(id);
      try {
        open();
        receive(db,{id:"linq:preflight",channel:"imessage",text});
        const first = db.prepare("SELECT * FROM tasks").get();
        await advance(db,first,api,assert.fail,settings);
        assert.equal(task(first.id).state,"unverified");
        assert.equal(task(first.id).turn,mixed ? "independent" : null);
        const saved = wait(first.id);
        assert.equal(saved.connector,connector);
        assert.equal(saved.continuation,null);
        assert.equal(db.prepare("SELECT 1 AS recorded FROM personal_connection_preflight_reads WHERE token=?").get(saved.token)?.recorded,1);
        assert.equal(db.prepare("SELECT 1 FROM personal_connection_read_targets WHERE token=?").get(saved.token),undefined);

        db.close();
        open();
        const desk = hostedDesk(db,settings,api);
        desk.messageReceipt({id:"result:"+first.id,state:"delivered",receipt:"original-request"});
        ready = true;
        await desk.inbox({id:"continue",sender:"owner",text:"Try again",reply:"original-request"});
        worker(db,api,assert.fail,settings)();
        const child = await until(()=>wait(first.id).continuation);
        await advance(db,task(child),api,assert.fail,settings);
        if (receipt !== "missing") {
          assert.equal(task(child).cursor,1);
          assert.equal(task(child).state,"working");
          db.close();
          open();
          await advance(db,task(child),api,assert.fail,settings);
        }
        assert.equal(workRun(db,child).id,workRun(db,first.id).id);
        assert.equal(starts.at(-1).personal_connector_account,connector);
        assert.ok(starts.at(-1).message.includes(reconnect));
        if (mixed) assert.match(task(first.id).progress,/90 minutes is 1.5 hours/);
        if (receipt === "fresh") {
          assert.equal(task(child).state,"success");
          assert.match(task(child).progress,/checked the saved source/);
          assert.equal(wait(first.id).continuation,child);
        } else {
          assert.equal(task(child).state,"unverified");
          assert.match(task(child).progress,/couldn’t verify the remaining/);
          assert.doesNotMatch(task(child).progress,/checked the saved source/);
          assert.equal(wait(first.id).continuation,null);
          assert.equal(wait(first.id).token,saved.token);
        }
      } finally {
        db?.close();
        rmSync(directory,{recursive:true,force:true});
      }
    });
  }
});

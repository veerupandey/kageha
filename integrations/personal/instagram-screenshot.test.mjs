import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { historicalInstagramScreenshotSource, initInstagramScreenshotSightings, instagramDeliveredSlidesSighting, instagramLookupContinuation, instagramScreenshotSighting, recordInstagramScreenshotSighting } from "./instagram-screenshot.mjs";
import { initResults } from "./results.mjs";

const channel = "imessage";
const selected = {id:"a1111111-1111-4111-8111-111111111111",version:"draft-version"};
const now = 1_000_000;

function fixture(t) {
  const db = new DatabaseSync(":memory:");
  t.after(()=>db.close());
  db.exec(`CREATE TABLE inbox(id TEXT PRIMARY KEY, channel TEXT, text TEXT);
    CREATE TABLE hosted_inbound(id TEXT PRIMARY KEY, request TEXT);
    CREATE TABLE outbox(id TEXT PRIMARY KEY, channel TEXT, state TEXT, receipt TEXT);
    CREATE TABLE phone_delivery_times(id TEXT PRIMARY KEY, delivered INTEGER);
    CREATE TABLE imessage_tapbacks(ack TEXT PRIMARY KEY, outcome TEXT);
    CREATE TABLE tasks(id INTEGER PRIMARY KEY, request TEXT, channel TEXT, state TEXT, media TEXT, session TEXT);
    CREATE TABLE incoming_files(id TEXT PRIMARY KEY, task INTEGER, command TEXT, mime TEXT, bytes BLOB);
    CREATE TABLE personal_work_runs(task INTEGER PRIMARY KEY, work INTEGER NOT NULL);
    CREATE TABLE personal_revision_sources(task INTEGER PRIMARY KEY, source INTEGER NOT NULL);
    CREATE TABLE result_files(id TEXT PRIMARY KEY, task INTEGER NOT NULL, mime TEXT);`);
  initInstagramScreenshotSightings(db);
  const arrive = (name,reported = true) => {
    db.prepare("INSERT INTO hosted_inbound VALUES(?,?)").run(name,"request:"+name);
    if (reported) db.prepare("INSERT INTO inbox VALUES(?,?,?)").run("linq:"+name,channel,"");
  };
  const send = (id,receipt,when,state = "delivered",via = channel) => {
    db.prepare("INSERT INTO outbox VALUES(?,?,?,?)").run(id,via,state,receipt);
    db.prepare("INSERT INTO phone_delivery_times VALUES(?,?)").run(id,when);
  };
  const look = ({quotedReceipt,id="linq:confirm",via=channel,time=now,messageTime}={}) => {
    const found = instagramScreenshotSighting(db,{id,channel:via,quotedReceipt,now:time,messageTime});
    return found && {...found};
  };
  const record = draft=>recordInstagramScreenshotSighting(db,{id:"linq:screenshot",channel,draft});
  const historical = ({quotedReceipt,id="linq:confirm",via=channel,time=now,messageTime,withBytes,continuation}={}) =>
    historicalInstagramScreenshotSource(db,{id,channel:via,quotedReceipt,now:time,messageTime,
      lookupContinuation:instagramLookupContinuation(continuation)},{withBytes});
  const legacy = (name,when = now-50) => {
    arrive(name);
    db.prepare("INSERT INTO tasks VALUES(460,?,?,'success',NULL,'local-session')").run("request:"+name,channel);
    db.prepare("INSERT INTO personal_work_runs VALUES(460,460)").run();
    db.prepare("INSERT INTO incoming_files VALUES(?,460,NULL,'image/jpeg',?)").run("linq:"+name,Buffer.from("original photo bytes"));
    send("result:460","description-receipt",when);
    return {id:"linq:"+name};
  };
  const followup = (task,name,ownerText,when = now-25) => {
    arrive(name);
    db.prepare("UPDATE inbox SET text=? WHERE id=?").run(ownerText,"linq:"+name);
    db.prepare("INSERT INTO tasks VALUES(?,?,?,'success',NULL,'local-session')").run(task,"request:"+name,channel);
    db.prepare("INSERT INTO personal_work_runs VALUES(?,460)").run(task);
    send("result:"+task,name+"-receipt",when);
  };
  return {db,arrive,send,look,record,historical,legacy,followup};
}

test("an explicit reply uses only the exact delivered sighting on this owner's iMessage line", t=>{
  const {arrive,send,look,record} = fixture(t);
  arrive("screenshot");
  record(selected);
  record({...selected,version:"must-not-replace-the-original"});
  arrive("intervening");
  send("ack:linq:screenshot","receipt",1);
  send("another-draft","unrelated",now);
  arrive("confirm",false);
  assert.deepEqual(look({quotedReceipt:"receipt"}),selected);
  assert.equal(look({quotedReceipt:"unrelated"}),null);
  assert.equal(look({quotedReceipt:"receipt",via:"whatsapp"}),null);
  assert.equal(look(),null);

  send("reused-receipt","receipt",now,"sent");
  assert.equal(look({quotedReceipt:"receipt"}),null);
});

test("replying to the owner's original screenshot uses its acknowledged sighting, with outbound receipt precedence", t=>{
  const {db,arrive,send,look,record} = fixture(t);
  arrive("screenshot");
  record(selected);
  arrive("intervening");
  send("ack:linq:screenshot","receipt",1,"sent");
  arrive("confirm",false);
  assert.equal(look({quotedReceipt:"screenshot"}),null);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id='ack:linq:screenshot'").run();
  assert.deepEqual(look({quotedReceipt:"screenshot"}),selected);
  assert.equal(look({quotedReceipt:"intervening"}),null);
  send("unrelated-outbound","screenshot",now);
  assert.equal(look({quotedReceipt:"screenshot"}),null);
  assert.deepEqual(look({quotedReceipt:"receipt"}),selected);
});

test("an unquoted follow-up uses the immediate delivered screenshot acknowledgment only while recent", t=>{
  const {db,arrive,send,look,record} = fixture(t);
  arrive("screenshot");
  record(selected);
  send("ack:linq:screenshot","receipt",now-50,"sent");
  arrive("confirm",false);
  assert.equal(look(),null);
  db.prepare("UPDATE outbox SET state='read' WHERE id='ack:linq:screenshot'").run();
  assert.deepEqual(look(),selected);
  assert.equal(look({messageTime:now-51}),null);
  assert.deepEqual(look({messageTime:now-49}),selected);
  assert.equal(look({time:now+15*60_000}),null);
  assert.deepEqual(look({quotedReceipt:"receipt",time:now+15*60_000}),selected);
});

test("controls, newer requests, and newer deliveries fence unquoted draft sightings", t=>{
  const {db,arrive,send,look,record} = fixture(t);
  arrive("screenshot");
  record(selected);
  send("pending-before-screenshot","late",null,"pending");
  send("ack:linq:screenshot","receipt",now-100);
  arrive("confirm",false);
  send("tapback","tapback-receipt",now-10);
  db.prepare("INSERT INTO imessage_tapbacks VALUES('tapback','applied')").run();
  assert.deepEqual(look(),selected);
  db.prepare("UPDATE outbox SET state='delivered' WHERE id='pending-before-screenshot'").run();
  db.prepare("UPDATE phone_delivery_times SET delivered=? WHERE id='pending-before-screenshot'").run(now-30);
  assert.equal(look(),null);
  assert.deepEqual(look({quotedReceipt:"receipt"}),selected);
  db.prepare("UPDATE outbox SET state='cancelled' WHERE id='pending-before-screenshot'").run();
  arrive("hidden-control",false);
  arrive("still-later",false);
  assert.equal(look(),null);
  assert.equal(look({id:"linq:still-later"}),null);
});

test("an unquoted reply cannot use implicit carrier context without hosted arrival data", t=>{
  const {db,look} = fixture(t);
  db.exec("DROP TABLE hosted_inbound; DROP TABLE imessage_tapbacks;");
  assert.equal(look(),null);
});

test("a saved carousel uses exact delivered members, with different rules for a quoted slide and an unquoted follow-up", t=>{
  const {db,arrive,send} = fixture(t);
  initResults(db);
  const ownerRequest = "linq:resend:with-colon";
  arrive("resend:with-colon");
  arrive("confirm",false);
  db.prepare("INSERT INTO result_requests VALUES(?,420,?,'done')").run(ownerRequest,channel);
  db.prepare("INSERT INTO result_request_scopes VALUES(?,'saved-draft-slides',NULL)").run(ownerRequest);
  const track = db.prepare("INSERT INTO instagram_slide_deliveries VALUES(?,?,?,?,?)");
  track.run("first-file",ownerRequest,selected.id,selected.version,1);
  track.run("second-file",ownerRequest,selected.id,selected.version,2);
  track.run("caption:resend:with-colon:1000",ownerRequest,selected.id,selected.version,null);
  send("first-file","first-receipt",now-100);
  send("caption:resend:with-colon:1000","caption-receipt",now-80);
  send("second-file","second-receipt",null,"failed");
  const follow = (quotedReceipt,individual=false,messageTime=now,carousel=false,motion=false)=>instagramDeliveredSlidesSighting(db,{
    id:"linq:confirm",channel,quotedReceipt,messageTime,now,
  },{individual,carousel,motion});
  const match = {id:selected.id,version:selected.version,request:ownerRequest,position:null,source:420,ready:true};
  assert.deepEqual(follow(),{...match,ready:false});
  assert.deepEqual(follow("caption-receipt"),match);
  assert.equal(follow("first-receipt"),null);
  assert.deepEqual(follow("first-receipt",false,now,true),match);
  assert.deepEqual(follow("first-receipt",true),{...match,position:1});
  assert.equal(follow("caption-receipt",true),null);
  send("download:second-file","download-receipt",now-60);
  assert.deepEqual(follow(),match);
  assert.deepEqual(follow("download-receipt",true),{...match,position:2});
  assert.equal(follow(undefined,false,now-61),null);
  assert.deepEqual(follow(undefined,false,now-61,false,true),{...match,ready:false,ambiguous:true});

  send("backlog-notice","background-receipt",now-40);
  assert.equal(follow(),null);
  assert.deepEqual(follow(undefined,false,now,false,true),match);

  send("caption:resend:with-colon:2000","untracked-receipt",now-10);
  assert.equal(follow(),null);
  assert.deepEqual(follow(undefined,false,now,false,true),{...match,ready:false,ambiguous:true});
  assert.equal(follow("untracked-receipt"),null);
  assert.deepEqual(follow("caption-receipt"),match);
});

test("historical photos resolve by exact owner and delivered description receipts, even across other turns", t=>{
  const {arrive,send,historical,legacy} = fixture(t);
  const source = legacy("screenshot",1);
  arrive("intervening");
  arrive("confirm",false);
  send("result:460:1200","description-part-two",2);
  send("result:460:asset","not-a-description",3);

  assert.deepEqual(historical({quotedReceipt:"screenshot"}),source);
  assert.deepEqual(historical({quotedReceipt:"description-receipt"}),source);
  assert.deepEqual(historical({quotedReceipt:"description-part-two",withBytes:true}),
    {...source,bytes:Buffer.from("original photo bytes")});
  assert.equal(historical({quotedReceipt:"not-a-description"}),null);
  assert.equal(historical({quotedReceipt:"intervening"}),null);
  assert.equal(historical({quotedReceipt:"description-receipt",via:"whatsapp"}),null);
  send("unrelated-outbound","screenshot",now);
  assert.equal(historical({quotedReceipt:"screenshot"}),null);
});

test("historical recovery requires the single untouched attachment of a completed image-only owner turn", t=>{
  const {db,arrive,historical,legacy,record} = fixture(t);
  const source = legacy("screenshot");
  arrive("confirm",false);
  const quoted = ()=>historical({quotedReceipt:"description-receipt"});
  assert.deepEqual(quoted(),source);
  db.prepare("UPDATE inbox SET text='Describe this picture' WHERE id=?").run(source.id);
  assert.equal(quoted(),null);
  db.prepare("UPDATE inbox SET text='' WHERE id=?").run(source.id);
  db.prepare("INSERT INTO incoming_files VALUES('second-photo',460,NULL,'image/jpeg',?)").run(Buffer.from("another photo"));
  assert.equal(quoted(),null);
  db.prepare("DELETE FROM incoming_files WHERE id='second-photo'").run();
  db.prepare("INSERT INTO incoming_files VALUES(?,NULL,NULL,'image/jpeg',?)").run(source.id+":1",Buffer.from("unbound second photo"));
  assert.equal(quoted(),null);
  db.prepare("DELETE FROM incoming_files WHERE id=?").run(source.id+":1");
  db.prepare("UPDATE incoming_files SET command='old-command',mime='image/jpeg' WHERE id=?").run(source.id);
  assert.equal(quoted(),null);
  db.prepare("UPDATE incoming_files SET command=NULL,mime='application/pdf' WHERE id=?").run(source.id);
  assert.equal(quoted(),null);
  db.prepare("UPDATE incoming_files SET mime='image/jpeg' WHERE id=?").run(source.id);
  db.prepare("UPDATE tasks SET state='cancelled' WHERE id=460").run();
  assert.equal(quoted(),null);
  db.prepare("UPDATE tasks SET state='success' WHERE id=460").run();
  assert.deepEqual(quoted(),source);
  record(selected);
  assert.equal(quoted(),null);
});

test("an unquoted legacy reply requires a recent delivered description and uninterrupted carrier and inbox order", t=>{
  const {db,arrive,send,historical,legacy} = fixture(t);
  const source = legacy("screenshot");
  arrive("confirm",false);
  assert.deepEqual(historical({messageTime:now}),source);
  assert.equal(historical(),null);
  assert.equal(historical({messageTime:now-51}),null);
  assert.equal(historical({messageTime:now+5001}),null);
  assert.equal(historical({messageTime:now+15*60_000,time:now+15*60_000}),null);
  send("unrelated-delivery","unrelated-receipt",now-10);
  assert.equal(historical({messageTime:now}),null);
  db.prepare("INSERT INTO imessage_tapbacks VALUES('unrelated-delivery','applied')").run();
  assert.deepEqual(historical({messageTime:now}),source);
  arrive("another-accepted-inbound",false);
  assert.equal(historical({messageTime:now}),null);
  assert.equal(historical({id:"linq:another-accepted-inbound",messageTime:now}),null);
});

test("quoting a completed lookup of a legacy screenshot retrieves the original owner image", t=>{
  const {db,arrive,send,historical,legacy,followup} = fixture(t);
  const source = legacy("screenshot",10);
  followup(461,"lookup","Did you find this?",20);
  followup(462,"second-lookup","Have you found this carousel yet?",30);
  arrive("confirm",false);
  assert.deepEqual(historical({quotedReceipt:"lookup"}),source);
  assert.deepEqual(historical({quotedReceipt:"second-lookup-receipt",withBytes:true}),
    {...source,bytes:Buffer.from("original photo bytes")});
  send("result:462:1200","second-lookup-part-two",35,"read");
  assert.deepEqual(historical({quotedReceipt:"second-lookup-part-two"}),source);
  assert.equal(historical({quotedReceipt:"second-lookup-receipt",via:"whatsapp"}),null);
  db.prepare("UPDATE outbox SET state='pending' WHERE id='result:462'").run();
  assert.equal(historical({quotedReceipt:"second-lookup"}),null);
  assert.equal(historical({quotedReceipt:"second-lookup-part-two"}),null);
  send("unrelated-outbound","lookup",now);
  assert.equal(historical({quotedReceipt:"lookup"}),null);
});

test("a historical screenshot lookup cannot bridge a changed work item, media, or another session", t=>{
  const {db,arrive,historical,legacy,followup} = fixture(t);
  const source = legacy("screenshot");
  followup(461,"first-lookup","Did you find this?");
  followup(462,"second-lookup","Did you find this?");
  arrive("confirm",false);
  const lookup = ()=>historical({quotedReceipt:"second-lookup-receipt"});
  assert.deepEqual(lookup(),source);
  db.prepare("UPDATE inbox SET text='Edit the caption for this one' WHERE id='linq:first-lookup'").run();
  assert.equal(lookup(),null);
  db.prepare("UPDATE inbox SET text='Did you find this?' WHERE id='linq:first-lookup'").run();
  db.prepare("UPDATE tasks SET session='different-session' WHERE id=461").run();
  assert.equal(lookup(),null);
  db.prepare("UPDATE tasks SET session='local-session' WHERE id=461").run();
  db.prepare("INSERT INTO incoming_files VALUES('linq:first-lookup:1',NULL,NULL,'image/jpeg',?)").run(Buffer.from("another image"));
  assert.equal(lookup(),null);
  db.prepare("DELETE FROM incoming_files WHERE id='linq:first-lookup:1'").run();
  db.prepare("INSERT INTO result_files(id,task) VALUES('new-result-image',461)").run();
  assert.equal(lookup(),null);
  db.prepare("DELETE FROM result_files WHERE task=461").run();
  db.prepare("INSERT INTO personal_revision_sources VALUES(461,459)").run();
  assert.equal(lookup(),null);
  db.prepare("DELETE FROM personal_revision_sources WHERE task=461").run();
  db.prepare("UPDATE tasks SET session='different-session' WHERE id=460").run();
  assert.equal(lookup(),null);
});

test("an adjacent historical lookup requires the most recent owner arrival and its delivered result", t=>{
  const {arrive,send,historical,legacy,followup} = fixture(t);
  const source = legacy("screenshot",10);
  followup(461,"lookup","Did you find this?");
  arrive("confirm",false);
  assert.deepEqual(historical({messageTime:now}),source);
  assert.equal(historical(),null);
  assert.equal(historical({messageTime:now-30}),null);
  assert.equal(historical({messageTime:now+15*60_000,time:now+15*60_000}),null);
  send("unrelated-outbound","intervening-receipt",now-10);
  assert.equal(historical({messageTime:now}),null);
  assert.deepEqual(historical({quotedReceipt:"lookup-receipt"}),source);
  arrive("hidden-control",false);
  assert.equal(historical({messageTime:now}),null);
  assert.equal(historical({id:"linq:hidden-control",messageTime:now}),null);
});

test("a short lookup retry follows the last completed lookup even after the image recency window", t=>{
  const {db,arrive,send,historical,legacy,followup} = fixture(t);
  const source = legacy("screenshot",10);
  followup(461,"lookup","Did you find this?",20);
  arrive("confirm",false);
  const retry = {time:30*60_000,messageTime:30*60_000,continuation:"Please locate"};
  assert.equal(historical({...retry,continuation:"Make slide two a video"}),null);
  assert.equal(historical({...retry,messageTime:19}),null);
  assert.deepEqual(historical(retry),source);
  assert.deepEqual(historical({...retry,quotedReceipt:"lookup-receipt"}),source);
  db.prepare("UPDATE inbox SET text='That’s the one' WHERE id='linq:lookup'").run();
  assert.equal(historical(retry),null);
  db.prepare("UPDATE inbox SET text='Did you find this?' WHERE id='linq:lookup'").run();
  send("intervening-outbound","unrelated",30);
  assert.equal(historical(retry),null);
  assert.deepEqual(historical({...retry,quotedReceipt:"lookup-receipt"}),source);
  arrive("intervening-control",false);
  send("another-outbound","another",40);
  assert.equal(historical({...retry,id:"linq:intervening-control"}),null);
});

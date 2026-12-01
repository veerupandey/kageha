import assert from "node:assert/strict";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal, notice, receive } from "./assistant.mjs";
import { connectionLink, connectionRecovery, recoveryStorage } from "./connections.mjs";
import { configureContinuity, linkTopicTurn } from "./continuity.mjs";

test("phone status keeps available findings and only links unresolved reads in the current revision", t => {
  const db = journal(":memory:");
  t.after(()=>db.close());
  initActions(db);
  configureContinuity(db,true);
  const origin = "https://desk.example.test";
  const send = (id,text,options={})=>receive(db,{id:`linq:${id}`,channel:"imessage",text,connectionOrigin:origin,...options});
  const label = "Cedar renewal";
  send("original","Check Google Calendar, Gmail, and Google Drive for the Cedar renewal.",{
    topicChoice:{work:null,label,reason:"new"},
  });
  const {id:original} = db.prepare("SELECT id FROM tasks").get();
  const gmail = connectionRecovery(db,original,"gmail","gmail-"+"a".repeat(32));
  const drive = connectionRecovery(db,original,"google-drive","google-drive-"+"b".repeat(32),"metadata");
  const gmailLink = connectionLink(origin,gmail.connector,gmail.token);
  const driveLink = connectionLink(origin,drive.connector,drive.token);
  const calendarFinding = "The renewal meeting is on February 2.";
  const gmailFinding = "Gmail confirms the payment deadline is February 12.";
  const driveFinding = "Drive lists the correct renewal contract.";
  // A partial delivered by a previous version has saved text but no raw-findings row.
  const partial = `${calendarFinding}\n\nReconnect Gmail here. ${gmailLink}\n\nConnect Google Drive here. ${driveLink}`;
  db.prepare("UPDATE tasks SET state='unverified',progress=?,session='cedar' WHERE id=?").run(partial,original);
  notice(db,`result:${original}`,"imessage",partial);
  db.prepare("UPDATE outbox SET receipt='partial-receipt',state='delivered' WHERE id=?").run(`result:${original}`);
  const recovered = (read, findings, progress=findings) => {
    const child = Number(db.prepare("INSERT INTO tasks(request,text,channel,state,session,progress) VALUES(?,?,'imessage','success','cedar',?)")
      .run(`recovery-${read.connector}`,`Resume ${read.connector}`,progress).lastInsertRowid);
    linkTopicTurn(db,child,original,`Resume ${read.connector}`);
    db.prepare(`UPDATE ${recoveryStorage(read)} SET continuation=? WHERE token=?`).run(child,read.token);
    db.prepare("INSERT INTO personal_connection_findings VALUES(?,?)").run(child,findings);
  };

  const blocked = send("all-blocked","Status");
  assert.ok(blocked.includes(calendarFinding));
  assert.ok(blocked.includes(gmailLink));
  assert.ok(blocked.includes(driveLink));
  recovered(gmail,gmailFinding,gmailFinding + "\n\nI still need to check Google Drive.");
  const status = send("partial","Status",{quotedReceipt:"partial-receipt"});
  assert.ok(status.includes(calendarFinding));
  assert.ok(status.includes(gmailFinding));
  assert.ok(status.includes(driveLink));
  assert.match(status,/Google Drive file lists and metadata/);
  assert.ok(!status.includes(gmailLink));

  const final = [calendarFinding,gmailFinding,driveFinding].join(" ");
  recovered(drive,final);
  assert.equal(send("complete","Status"),final);
  assert.equal(db.prepare("SELECT count(*) n FROM tasks").get().n,3);
});

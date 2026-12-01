import assert from "node:assert/strict";
import { test } from "node:test";
import { journal } from "./assistant.mjs";
import { linkTopicTurn, linkWork, workContext } from "./continuity.mjs";
import { recordTopic } from "./topic-routing.mjs";

function project(t, objective) {
  const db = journal(":memory:");
  t.after(()=>db.close());
  const insert = db.prepare(`INSERT INTO tasks(request,text,channel,state) VALUES(?,?,'imessage',?)`);
  let sequence = 0;
  const add = (text,state="success")=>Number(insert.run("fixture-"+(++sequence),text,state).lastInsertRowid);
  const root = add(objective);
  linkWork(db,root,objective);
  recordTopic(db,{id:"opening",channel:"imessage"},root,root,{reason:"named",label:"Owner project"},null);
  return {db, run(text,state) {
    const id = add(text,state);
    linkTopicTurn(db,id,root,text);
    return id;
  }};
}

function exchanges(run, count=24) {
  for (let i=1;i<=count;i++) run(`What did version ${i} include? ${"Short finished detail. ".repeat(22)}`);
}

test("older audience and creative direction survive a long project while replacements and cancellations are respected",t=>{
  const {db,run}=project(t,"Create holiday matcha slides for our campaign.");
  exchanges(run,6);
  const early = run("Festive mood and sketchy slides please target Gen Z.");
  exchanges(run,72);
  const first = workContext(db,run("Use two subagents to research."));
  const directions = context=>Object.fromEntries(context.topic.active_owner_directions.map(row=>[row.kind,row]));
  assert.deepEqual(directions(first),{
    mood:{kind:"mood",turn:early,owner:"Festive mood"},
    style:{kind:"style",turn:early,owner:"sketchy slides"},
    audience:{kind:"audience",turn:early,owner:"please target Gen Z"},
  });

  const revised = run("Change the mood to calm. Target working parents instead.");
  const cancelled = run("Target corporate buyers. Change the style to photographic.","cancelled");
  run("What did the other person say?\n> Target children.\n> Change the mood to sad.");
  exchanges(run);
  const updated = workContext(db,run("Use two subagents to research."));
  assert.equal(directions(updated).style.turn,early);
  assert.equal(directions(updated).audience.turn,revised);
  assert.equal(directions(updated).mood.turn,revised);
  assert.match(directions(updated).audience.owner,/working parents/i);
  assert.doesNotMatch(JSON.stringify(updated.topic),/corporate buyers|Target children/);
  assert.equal(updated.topic.timeline.some(row=>row.turn===cancelled),false);
  assert.ok(Buffer.byteLength(JSON.stringify(updated))<=19000);

  const fresh = run("This is already published next post idea please launch agents to research.");
  assert.deepEqual(directions(workContext(db,fresh)),{});
  run("Which approaches fit this new post?");
  const replacement = workContext(db,run("Use two subagents to research."));
  assert.deepEqual(directions(replacement),{});
  assert.ok(replacement.topic.timeline.some(row=>row.turn===fresh));

  const refine = run("This is good, make it Gen Z let insta expert agents do all kind of research");
  exchanges(run);
  assert.deepEqual(directions(workContext(db,run("Use the imagineers to create the post."))),{
    audience:{kind:"audience",turn:refine,owner:"make it Gen Z"},
  });
});

test("an older posting or separate appointment time does not become a research constraint",t=>{
  const {db,run}=project(t,"Create holiday matcha slides for our campaign.");
  run("This is good, let’s post it in the morning at 7AM tomorrow.");
  let context = workContext(db,run("Please check the research and report what changed."));
  assert.equal(context.hard_constraints.time,undefined);
  run("Also schedule the vendor appointment at 5 pm.");
  context = workContext(db,run("Research public examples of creative carousel formats."));
  assert.equal(context.hard_constraints.time,undefined);
});

test("typed booking time and budget survive a separate posting request and retain owner corrections",t=>{
  const {db,run}=project(t,"Find an appointment for four guests under CAD 80, at 4:00.");
  run("Please schedule the announcement post at 7AM tomorrow.");
  assert.deepEqual(workContext(db,run("What are the current booking requirements?")).hard_constraints,
    {budget:"under CAD 80",party_size:"four",time:"at 4:00"});
  run("Actually, after 4:30. Keep everything else.");
  assert.deepEqual(workContext(db,run("What are the current booking requirements?")).hard_constraints,
    {budget:"under CAD 80",party_size:"four",time:"after 4:30"});
});

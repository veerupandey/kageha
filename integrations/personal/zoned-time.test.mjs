import assert from "node:assert/strict";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { flushDigest, journal, receive, requestId } from "./assistant.mjs";
import { eventFollows } from "./event-follows.mjs";
import { hostedDesk } from "./hosted.mjs";
import { advance } from "./runtime.mjs";
import { formatZonedInstant, zonedInstantParts } from "./zoned-time.mjs";

const vancouver = "America/Vancouver";
const losAngeles = "America/Los_Angeles";
const minute = 60_000;
const winter = "2026-11-27T23:00:00Z";
const newYear = "2027-01-01T07:30:00Z";
const partsFormat = {year:"numeric",month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit",
  second:"2-digit",hourCycle:"h23",timeZoneName:"longOffset"};
const settings = timezone=>({timezone,ownerPhone:"+12025550125",hosted:{origin:"https://desk.example.test",
  instance:"http://127.0.0.1:9",token:"timezone-regression-fixture-private-token"}});
const noProvider = ()=>assert.fail("This timezone regression must not reach a provider");

test("Vancouver stays on UTC−07 through winter while Los Angeles still changes clocks",()=>{
  for (const [iso,zone,day,clock,offset] of [
    ["2026-10-31T23:00:00Z",vancouver,"2026-10-31","16:00:00",7],
    ["2026-11-01T08:59:59Z",vancouver,"2026-11-01","01:59:59",7],
    ["2026-11-01T09:00:00Z",vancouver,"2026-11-01","02:00:00",7],
    ["2026-11-01T08:59:59Z",losAngeles,"2026-11-01","01:59:59",7],
    ["2026-11-01T09:00:00Z",losAngeles,"2026-11-01","01:00:00",8],
    ["2026-12-15T23:00:00Z",vancouver,"2026-12-15","16:00:00",7],
    ["2026-12-15T23:00:00Z",losAngeles,"2026-12-15","15:00:00",8],
    [newYear,vancouver,"2027-01-01","00:30:00",7],
    [newYear,losAngeles,"2026-12-31","23:30:00",8],
  ]) {
    const instant = new Date(iso);
    const values = Object.fromEntries(zonedInstantParts(instant,zone,partsFormat).map(({type,value})=>[type,value]));
    assert.equal([values.year,values.month,values.day].join("-"),day,zone+" local date for "+iso);
    assert.equal([values.hour,values.minute,values.second].join(":"),clock,zone+" local clock for "+iso);
    assert.match(values.timeZoneName,new RegExp("[-−]0"+offset+":00$"));
  }
  const text = formatZonedInstant(Date.parse(winter),vancouver,{hour:"2-digit",minute:"2-digit",hourCycle:"h23"},"en-GB");
  assert.equal(text,"16:00");
});

function calendarFile(start,rrule) {
  return {name:"timezone.ics",mime:"text/calendar",bytes:Buffer.from([
    "BEGIN:VCALENDAR","VERSION:2.0","METHOD:REQUEST","BEGIN:VEVENT","UID:zone-regression@example.test",
    "ORGANIZER:mailto:organizer@example.test","SEQUENCE:1","SUMMARY:Zone regression appointment",start,
    ...(rrule ? [rrule] : []),"END:VEVENT","END:VCALENDAR",
  ].join("\r\n"))};
}

function follow(db,zone,start,rrule) {
  const events = eventFollows(db,settings(zone),noProvider);
  const reply = events.control("Remind me one minute before it starts.",[calendarFile(start,rrule)],null,Date.UTC(2026,0,1));
  const row = db.prepare("SELECT id,event FROM followed_events").get();
  return {id:row.id,event:JSON.parse(row.event),due:db.prepare("SELECT due FROM event_alerts").get()?.due,reply};
}

test("forwarded local invitations distinguish the Vancouver and Los Angeles fall transitions",()=>{
  for (const [zone,civil,instant] of [
    [vancouver,"20261101T013000","2026-11-01T08:30:00Z"],
    [losAngeles,"20261101T013000",null],
    [vancouver,"20261101T023000","2026-11-01T09:30:00Z"],
    [losAngeles,"20261101T023000","2026-11-01T10:30:00Z"],
    [vancouver,"20270314T023000","2027-03-14T09:30:00Z"],
    [losAngeles,"20270314T023000",null],
  ]) {
    const db = journal(":memory:");
    try {
      const tracked = follow(db,zone,"DTSTART;TZID="+zone+":"+civil);
      assert.equal(tracked.event.startMs,instant ? Date.parse(instant) : null);
      if (instant) {
        assert.equal(tracked.due,Date.parse(instant)-minute);
        assert.equal(tracked.event.ambiguity,"");
      } else {
        assert.equal(tracked.due,undefined);
        assert.match(tracked.reply,/ambiguous.*which UTC offset/i);
      }
    } finally { db.close(); }
  }
});

test("a weekly invitation still asks for one occurrence across the zone split",()=>{
  for (const zone of [vancouver,losAngeles]) {
    const db = journal(":memory:");
    try {
      const tracked = follow(db,zone,"DTSTART;TZID="+zone+":20261101T023000","RRULE:FREQ=WEEKLY;COUNT=2");
      assert.match(tracked.reply,/which occurrence should I follow/i);
      assert.equal(tracked.event.startMs,null);
      assert.equal(tracked.due,undefined);
    } finally { db.close(); }
  }
});

test("a UTC organizer invitation keeps its stored instant and uses the owner's correct local display",async()=>{
  for (const [zone,clock] of [[vancouver,"4:00"],[losAngeles,"3:00"]]) {
    const db = journal(":memory:");
    try {
      const tracked = follow(db,zone,"DTSTART:20261127T230000Z");
      const id = "linq:timezone-regression";
      receive(db,{id,channel:"imessage",text:"When does it start now?"});
      const task = db.prepare("SELECT * FROM tasks WHERE request=?").get(requestId(id));
      db.prepare("INSERT INTO personal_event_preparations VALUES(?,?,?)").run(task.request,tracked.id,"timezone.ics");
      await advance(db,task,noProvider,noProvider,settings(zone));
      const reply = db.prepare("SELECT text FROM outbox WHERE id=?").get("result:"+task.id).text;
      assert.match(reply,new RegExp("\\b"+clock+"\\s+p\\.?m\\.?","i"));
      assert.match(reply,/timezone\.ics \(revision 1\)/);
      assert.equal(tracked.event.startMs,Date.parse(winter));
      assert.equal(db.prepare("SELECT due FROM event_alerts").get().due,Date.parse(winter)-minute);
    } finally { db.close(); }
  }
});

test("the daily digest keys New Year's evening to each owner's local date",()=>{
  for (const zone of [vancouver,losAngeles]) {
    const db = journal(":memory:");
    try {
      db.prepare("INSERT INTO digest(id,channel,note,created) VALUES('fixture','imessage','A fixture update.',0)").run();
      const notices = ()=>db.prepare("SELECT id FROM outbox WHERE id GLOB 'digest:*'").all().map(row=>row.id);
      flushDigest(db,zone,18,new Date(newYear));
      assert.deepEqual(notices(),zone === vancouver ? [] : ["digest:2026-12-31:imessage"]);
      if (zone === vancouver) {
        const sameEvening = new Date("2027-01-02T01:00:00Z");
        flushDigest(db,zone,18,sameEvening);
        flushDigest(db,zone,18,sameEvening);
        assert.deepEqual(notices(),["digest:2027-01-01:imessage"]);
      }
    } finally { db.close(); }
  }
});

test("quiet hours use the owner's local hour on both sides of midnight",()=>{
  for (const [zone,expectedWinter,expectedOvernight] of [[vancouver,true,false],[losAngeles,false,true]]) {
    const db = journal(":memory:");
    const now = Date.now;
    try {
      initActions(db);
      const desk = hostedDesk(db,settings(zone),noProvider);
      const hours = db.prepare("INSERT OR REPLACE INTO meta VALUES('quiet-hours',?)");
      hours.run("[16,17]");
      Date.now = ()=>Date.parse(winter);
      assert.equal(desk.digestMuted(),expectedWinter);
      hours.run("[22,0]");
      Date.now = ()=>Date.parse(newYear);
      assert.equal(desk.digestMuted(),expectedOvernight);
    } finally {
      Date.now = now;
      db.close();
    }
  }
});

import assert from "node:assert/strict";
import test from "node:test";
import { journal } from "./assistant.mjs";
import { eventFollows } from "./event-follows.mjs";

test("an incomplete Gmail catch-up cannot announce a lower organizer revision seen in the recent window", async () => {
  const db = journal(":memory:");
  const minute = 60_000;
  const day = 1440 * minute;
  const began = Date.UTC(2030, 0, 8, 17);
  const originalStart = began + 20 * day + 20 * minute;
  const finalStart = originalStart + 12 * minute;
  const organizer = "desk@example.test";
  const uid = "durable-studio-appointment";
  const authority = "fixture-gmail-grant";
  const request = "What should I bring to my Studio appointment? Remind me one minute before it starts.";

  function message(id, rev, start, received) {
    const timestamp = new Date(start).toISOString().replace(/[-:]|\.000/g, "");
    const calendar = Buffer.from([
      "BEGIN:VCALENDAR", "VERSION:2.0", "METHOD:REQUEST", "BEGIN:VEVENT", `UID:${uid}`,
      `ORGANIZER:mailto:${organizer}`, `SEQUENCE:${rev}`, "SUMMARY:Studio appointment",
      `DTSTART:${timestamp}`, "END:VEVENT", "END:VCALENDAR",
    ].join("\r\n")).toString("base64url");
    return {id, received:received / 1000, sender:organizer, calendar};
  }
  const original = message("known-v1", 1, originalStart, began - minute);
  const latest = message("older-high-sequence", 3, finalStart, began + 3 * day);
  const recent = message("recent-low-sequence", 2, finalStart + 31 * minute, began + 19 * day);
  let mail = [original];
  let exactCalls = 0;
  const api = async (route, {mode, sender, after, before, includeMessageIds}) => {
    if (!route.endsWith("/invitation-mail")) return {status:"absent"};
    if (mode === "followed_invitation") {
      assert.equal(sender, organizer);
      if (++exactCalls === 2) throw Object.assign(Error("Fixture Gmail outage"), {status:502});
    }
    const messages = mail.filter(message => (message.received > after && message.received < before) ||
      includeMessageIds?.includes(message.id));
    return {messages, authorizationId:authority};
  };
  const cfg = {timezone:"UTC",hosted:{origin:"https://personal.example.test"}};
  const moved = () => db.prepare("SELECT id FROM outbox WHERE id LIKE 'event:%:change:%:move'").all();
  const due = () => db.prepare("SELECT id FROM outbox WHERE id LIKE 'event:%:due:%'").all();
  try {
    let service = eventFollows(db, cfg, api);
    const {candidates} = await service.discoverPreparation({text:request,now:began});
    const {event} = service.prepareInbox(candidates[0], request, began);
    const revision = () => JSON.parse(db.prepare("SELECT event FROM followed_events WHERE id=?").get(event).event).rev;
    await service.poll(began + minute, true);
    assert.deepEqual(service.readyReminderEvents(), [event]);

    // Adding discovery changes the normal query scope to a seven-day lookback.
    db.prepare("INSERT INTO watches VALUES('owner:calendar-inbox','monitor',?,60000,'imessage')").run(originalStart);
    mail = [original,latest,recent];
    await service.poll(originalStart - minute, true);
    assert.equal(exactCalls, 2);
    assert.equal(revision(), 1);
    assert.deepEqual(moved(), []);
    assert.deepEqual(due(), []);
    assert.deepEqual(service.readyReminderEvents(), []);
    assert(db.prepare("SELECT through FROM event_gmail_catchups WHERE event=?").get(event));

    service = eventFollows(db, cfg, api);
    await service.poll(originalStart - minute, true);
    assert.equal(revision(), 3);
    assert.deepEqual(moved().map(({id}) => id), [`event:${event}:change:3:move`]);
    assert.deepEqual(due(), []);
    await service.poll(finalStart - minute - 1, true);
    assert.deepEqual(due(), []);
    await service.poll(finalStart - minute, true);
    assert.deepEqual(due().map(({id}) => id), [`event:${event}:due:${finalStart - minute}`]);
  } finally { db.close(); }
});

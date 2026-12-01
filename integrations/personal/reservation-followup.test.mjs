import { initActions } from "./actions.mjs";
import test from "node:test";
import { once } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import twilio from "twilio";
import { createService } from "./server.mjs";
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import { journal, receive, approvalQuestion } from "./assistant.mjs";
import { advance } from "./runtime.mjs";
import { configureContinuity } from "./continuity.mjs";
import { reservationFollowup } from "./reservation-followup.mjs";
import { useChatPage, addedPosts } from "./reservation-chat.mjs";
import { reservationIntent, reservationMail } from "./reservation-mail.mjs";

const link = "https://www.tbdine.com/reply?data=fixture-only";
const original = "Nov 20, 2026 at 7:30 PM for 4 guests";
const prompt = "I moved it to 8. Check my email and confirm with the restaurant.";
function mail(id, modified) {
  const subject =
    "Your reservation at Garden Pasta " + (modified ? "has been modified" : "is confirmed");
  const html =
    "<div>Confirmation #121020 of reservation for <b>Smith Alex</b> Reserved by: Alex</div>" +
    "<p>Date</p><b>Fri, Nov 20</b><p>Time</p><b>" +
    (modified ? "8:00 PM" : "7:30 PM") +
    "</b><p>Party Size</p><b>4 Guests</b>" +
    '<a href="' +
    link +
    '">Chat with Restaurant</a>';
  return {
    id,
    internalDate: modified ? "2" : "1",
    payload: {
      headers: [
        { name: "From", value: "Garden Pasta <noreply@tbdine.com>" },
        { name: "Subject", value: subject },
        {
          name: "Authentication-Results",
          value: "mx.google.com; dkim=pass header.i=@tbdine.com header.s=test",
        },
      ],
      parts: [{ mimeType: "text/html", body: { data: Buffer.from(html).toString("base64url") } }],
    },
  };
}
const message =
  "Hello, could you please confirm the existing table for 4 under Alex Smith on Fri, Nov 20 at 8:00 PM? Thank you.";
function fixture(db, options = {}) {
  let time = Date.parse("2026-11-20T23:00:00Z");
  const posts = options.posts || [
    { author: "Alex Smith", at: "Earlier", text: "You have made the reservation" },
  ];
  const record = {
    id: 9,
    kind: "dinner",
    session: "session",
    revision: 7,
    state: "confirmed",
    confirmation: original,
  };
  const history = [
    { kind: "submit", note: "Garden Pasta at 7:30 PM" },
    { kind: "confirm", note: original },
  ];
  const view = {
    vendor: "Garden Pasta",
    date: "Friday, November 20, 2026",
    clock: "8:00 PM",
    guests: 4,
    posts,
  };
  let sends = 0;
  const desk = async (q) => {
    if (q.op === "list") return { errands: [record] };
    if (q.op === "history") return { events: history };
    assert.equal(q.op, "verify_existing");
    assert.equal(q.errand, 9);
    record.confirmation = q.note;
    return {};
  };
  const api = async (route) => {
    assert.equal(route, "/api/integrations/gmail/reservation-mail");
    return { messages: [mail("1", false), mail("2", true)] };
  };
  const browser = async (url, fn) => {
    assert.equal(url, link);
    await fn({
      read: async () => structuredClone(view),
      send: async (body, reserve) => {
        if (await reserve()) {
          sends++;
          if (!options.drop) posts.push({ author: "Alex Smith", at: "New", text: body });
          if (options.lost) throw Error("lost response");
        }
      },
    });
  };
  const start = () =>
    reservationFollowup(db, {}, api, options.standalone ? null : desk, {
      browser: options.browser || browser,
      now: () => time,
      recheckMs: options.recheckMs ?? 1,
    });
  const run = async (route, id, service = start(), text = prompt) => {
    receive(db, { id, channel: route, text });
    const task = db.prepare("SELECT * FROM tasks ORDER BY id DESC LIMIT 1").get();
    await advance(db, task, api, null, { reservationFollowup: service.handle });
    return db.prepare("SELECT text FROM outbox WHERE id=?").get("result:" + task.id).text;
  };
  return { start, run, view, record, posts, tick: () => (time += 150000), sends: () => sends };
}

test("verification intent and private-link presentation", () => {
  assert.equal(reservationIntent(prompt), "contact");
  assert.equal(
    reservationIntent("Check my email for my existing reservation. Do not contact the restaurant."),
    "inspect",
  );
  assert.equal(reservationIntent("Book a table for four"), null);
  assert.ok(
    !approvalQuestion(
      "browser_fill",
      "browser_fill on " + link + " using observed control Message",
    ).includes("fixture-only"),
  );
  const spoof = mail("2", true);
  spoof.payload.headers.pop();
  assert.equal(reservationMail(spoof), null);
});
for (const [route, id] of [
  ["imessage", "linq:1"],
  ["imessage", "imsg:1"],
  ["whatsapp", "wa-self:1"],
]) {
  test(
    id + " handles the revision, deduplicates redelivery and reports a staff reply once",
    async () => {
      const db = journal(":memory:");
      try {
        const f = fixture(db);
        const service = f.start();
        assert.match(await f.run(route, id, service), /8:00 PM.*for 4.*121020.*No staff reply yet/);
        receive(db, { channel: route, id, text: prompt });
        await f.run(route, id + "-again", f.start());
        assert.equal(f.sends(), 1);
        assert.equal(
          db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE 'decision:%'").get().n,
          0,
        );
        assert.match(f.record.confirmation, /8:00 PM/);
        f.posts.push({
          author: "Garden Pasta",
          at: "Later",
          text: "We have you at 8:15, actually.",
        });
        f.tick();
        await service.poll();
        f.tick();
        await service.poll();
        const replies = db
          .prepare("SELECT text,channel FROM outbox WHERE id LIKE 'vendor-reply:%'")
          .all();
        assert.equal(replies.length, 1);
        assert.equal(replies[0].channel, route);
        assert.match(replies[0].text, /8:15/);
      } finally {
        db.close();
      }
    },
  );
}
test("deadline and owner cancellation both prevent an in-flight staff reply from being queued", async () => {
  for (const stop of ["deadline", "owner"]) {
    const db = journal(":memory:");
    try {
      const f = fixture(db);
      await f.run("imessage", "linq:open");
      f.posts.push({author:"Garden Pasta",at:"New reply",text:"A real staff reply"});
      f.tick();
      const poll = f.start().poll();
      if (stop === "owner") {
        db.prepare("UPDATE reservation_contacts SET until_ms=?").run(Date.now()+60000);
        assert.match(receive(db, {id:"linq:cancel",channel:"imessage",text:"Please cancel monitoring"}), /stopped/);
      } else {
        const now = f.tick();
        db.prepare("UPDATE reservation_contacts SET monitor_until=?").run(now);
      }
      await poll;
      await f.start().poll();
      assert.equal(db.prepare("SELECT count(*) n FROM outbox WHERE id LIKE 'vendor-reply:%'").get().n, 0);
      assert.equal(f.sends(), 1);
    } finally { db.close(); }
  }
});

test("read-only lookup and wrong vendor cause no dispatch", async () => {
  const db = journal(":memory:");
  try {
    const f = fixture(db);
    assert.match(
      await f.run(
        "imessage",
        "imsg:read",
        f.start(),
        "Check my email for the existing Garden Pasta reservation. Do not contact the restaurant.",
      ),
      /8:00 PM/,
    );
    assert.match(
      await f.run(
        "imessage",
        "imsg:wrong",
        f.start(),
        "Check my email for my existing reservation and confirm with Magnolia.",
      ),
      /couldn’t match/,
    );
    assert.equal(f.sends(), 0);
  } finally {
    db.close();
  }
});
test("disagreement asks for clarification and preserves the original confirmation", async () => {
  const db = journal(":memory:");
  try {
    const f = fixture(db);
    f.view.clock = "7:45 PM";
    assert.match(
      await f.run("imessage", "imsg:m"),
      /email shows.*8:00 PM.*booking page shows.*7:45 PM/,
    );
    assert.match(f.posts.at(-1).text, /clarify/);
    assert.equal(f.record.confirmation, original);
  } finally {
    db.close();
  }
});
test("lost receipt after dispatch reconciles on restart without sending again", async () => {
  const db = journal(":memory:");
  try {
    const f = fixture(db, { lost: true });
    assert.match(await f.run("imessage", "linq:lost"), /can’t verify/);
    f.tick();
    await f.start().poll();
    assert.equal(db.prepare("SELECT phase FROM reservation_contacts").get().phase, "posted");
    assert.equal(f.sends(), 1);
  } finally {
    db.close();
  }
});
test("an older identical guest message does not prove a new send", async () => {
  const db = journal(":memory:");
  try {
    const f = fixture(db, { drop: true });
    f.posts.push({ author: "Alex Smith", at: "Earlier", text: message });
    assert.match(await f.run("imessage", "linq:drop"), /can’t verify/);
    await f.run("imessage", "linq:repeat");
    assert.equal(f.sends(), 1);
    assert.equal(addedPosts(f.posts, []), null);
  } finally {
    db.close();
  }
});
test("real Chromium checkout chat waits for the delayed authored transcript row", async () => {
  const browser = await chromium.launch({
    executablePath:
      process.env.CHROMIUM_BIN ||
      (process.platform === "darwin"
        ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
        : "/usr/bin/chromium"),
  });
  const db = journal(":memory:");
  try {
    const page = await browser.newPage();
    await page.route("**/*", (route) =>
      route.request().url() === link
        ? route.fulfill({
            contentType: "text/html",
            body: `
      <div class="p-reservation-details__reservation__content"><h3>Garden Pasta</h3><p>Friday, November 20, 2026 at 8:00 PM<br>Table for 4 people</p></div>
      <div class="p-reservation-chat"><div class="postItem"><div class="infos"><strong>Alex Smith</strong></div><span class="date">Earlier</span><span class="postText">Reservation created</span></div>
      <textarea placeholder="Click here to reply"></textarea><a href="#send">Send</a></div>
      <script>document.querySelector('a').onclick=e=>{e.preventDefault();const copy=document.querySelector('.postItem').cloneNode(true);
      copy.querySelector('.postText').textContent=document.querySelector('textarea').value;copy.querySelector('.date').textContent='Now';
      setTimeout(()=>document.querySelector('.p-reservation-chat').append(copy),10)};</script>`,
          })
        : route.abort(),
    );
    await page.goto(link);
    const f = fixture(db, {
      browser: (url, op) => useChatPage(page, url, op),
      recheckMs: 500,
    });
    assert.match(
      await f.run("imessage", "linq:browser"),
      /Your question is in the restaurant chat/,
    );
    assert.equal(await page.locator(".postText").count(), 2);
  } finally {
    db.close();
    await browser.close();
  }
});

test("expired reservation, ambiguous identity, and a generated task cannot send", async () => {
  const db = journal(":memory:");
  try {
    const f = fixture(db);
    f.view.date = "Friday, November 13, 2026";
    assert.match(await f.run("imessage", "linq:past"), /time has passed/);
    assert.equal(f.sends(), 0);
    f.view.vendor = "Another restaurant";
    assert.match(await f.run("imessage", "linq:other"), /couldn’t verify/);
    assert.equal(f.sends(), 0);
    const row = db
      .prepare("INSERT INTO tasks(request,text,channel) VALUES('watch-generated',?,'imessage')")
      .run(prompt);
    assert.equal(
      await f.start().handle(db.prepare("SELECT * FROM tasks WHERE id=?").get(row.lastInsertRowid)),
      false,
    );
  } finally {
    db.close();
  }
});
test("unrelated restaurant questions and a conditional suggestion do not authorize a send", () => {
  assert.equal(reservationIntent("Ask the restaurant about parking for my reservation."), null);
  assert.notEqual(
    reservationIntent("If my reservation is missing, contact the restaurant to confirm."),
    "contact",
  );
});

for (const channel of ["imessage", "whatsapp"]) {
  test(
    channel + " standalone authenticated input reaches the normal outbound adapter",
    async () => {
      const db = journal(":memory:"),
        f = fixture(db, { standalone: true });
      const cfg = {
        ownerPhone: "+15555550101",
        macOwner: "+15555550101",
        number: "+15555550102",
        wa: "whatsapp:+15555550102",
        sid: "AC" + "0".repeat(32),
        auth: "fixture",
        publicUrl: "https://fixture.example",
        backendToken: "test-token",
        bridgeToken: "test-bridge",
      };
      const outgoing = [];
      const server = createService(cfg, db, {
        api: async () => {
          throw Error("Unexpected backend call");
        },
        client: {
          messages: {
            create: async (item) => {
              outgoing.push(item);
              return { sid: "SM-fixture" };
            },
          },
        },
        createReservations: () => f.start(),
      });
      server.listen(0, "127.0.0.1");
      await once(server, "listening");
      const base = "http://127.0.0.1:" + server.address().port;
      const text =
        "I moved my Garden Pasta reservation to 8. Check my email and confirm with the restaurant.";
      async function bridge(path, body) {
        const response = await fetch(base + path, {
          method: "POST",
          headers: { authorization: "Bearer test-bridge", "content-type": "application/json" },
          body: JSON.stringify(body),
        });
        assert.equal(response.status, 200);
        return response.json();
      }
      try {
        if (channel === "imessage")
          await bridge("/bridge/receive", { sender: cfg.macOwner, id: "phone-video-thread", text });
        else {
          const params = {
            MessageSid: "SM-in",
            AccountSid: cfg.sid,
            From: "whatsapp:" + cfg.ownerPhone,
            To: cfg.wa,
            Body: text,
          };
          const signature = twilio.getExpectedTwilioSignature(
            cfg.auth,
            cfg.publicUrl + "/carrier/message",
            params,
          );
          const response = await fetch(base + "/carrier/message", {
            method: "POST",
            headers: { "x-twilio-signature": signature },
            body: new URLSearchParams(params),
          });
          assert.equal(response.status, 200);
        }
        const deadline = Date.now() + 5000;
        let body;
        while (!body && Date.now() < deadline) {
          if (channel === "imessage") {
            const row = (await bridge("/bridge/poll", {})).messages.find((m) =>
              m.id.startsWith("result:"),
            );
            if (row) {
              body = row.text;
              await bridge("/bridge/receipt", { kind: "message", id: row.id, state: "sent" });
            }
          } else body = outgoing.find((m) => m.body?.includes("8:00 PM"))?.body;
          if (!body) await new Promise((resolve) => setTimeout(resolve, 30));
        }
        assert.match(body, /8:00 PM.*No staff reply yet/);
        assert.equal(f.sends(), 1);
      } finally {
        server.closeAllConnections();
        await new Promise((resolve) => server.close(resolve));
        db.close();
      }
    },
  );
}

test("reopening the delivery journal recovers the post after a lost browser response", async () => {
  const dir = mkdtempSync(path.join(tmpdir(), "reservation-restart-"));
  const file = path.join(dir, "journal.sqlite");
  let db = journal(file);
  try {
    const first = fixture(db, { lost: true });
    await first.run("imessage", "linq:restart");
    assert.equal(first.sends(), 1);
    db.close();
    db = journal(file);
    const next = fixture(db, { posts: first.posts });
    next.tick();
    await next.start().poll();
    assert.equal(next.sends(), 0);
    assert.equal(db.prepare("SELECT phase FROM reservation_contacts").get().phase, "posted");
    assert.equal(db.prepare("SELECT state FROM tasks").get().state, "success");
  } finally {
    db.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("the continuity pilot obtains exact approval before sending a reservation message", async () => {
  const db = journal(":memory:");
  try {
    initActions(db);
    configureContinuity(db, "imessage");
    const f = fixture(db);
    const service = f.start();
    receive(db,{id:"linq:approve-fixture",channel:"imessage",text:prompt});
    const current = () => db.prepare("SELECT * FROM tasks ORDER BY id LIMIT 1").get();
    await service.handle(current());
    assert.equal(f.sends(),0);
    assert.equal(current().state,"waiting");
    const task = current().id;
    const {approval_id:proposal,detail} = JSON.parse(current().decision);
    assert.equal(detail,message);
    receive(db,{id:"linq:go-ahead",channel:"imessage",text:"Go ahead"});
    assert.equal(current().state,"waiting");
    receive(db,{id:"linq:wrong",channel:"imessage",text:"Approve #"+task+" R-"+"0".repeat(24)});
    assert.equal(current().state,"waiting");
    const consent = {id:"linq:exact",channel:"imessage",text:"Approve #"+task+" "+proposal};
    receive(db,consent);
    receive(db,consent);
    assert.equal(current().state,"queued");
    await service.handle(current());
    await f.start().handle(current());
    assert.equal(f.sends(),1);
  } finally { db.close(); }
});

import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { once } from "node:events";
import http from "node:http";
import test from "node:test";
import { initActions } from "./actions.mjs";
import { journal } from "./assistant.mjs";
import { checkoutObservation } from "./booking-checkout.mjs";
import { hostedDesk } from "./hosted.mjs";

const vendor = "Juniper Table";
const browser = "private-browser";
const target = "managed-booking-tab";
const checkoutDocument = "checkout-document";
const confirmationDocument = "confirmation-document";
const checkout = "https://www.tbdine.com/book/restaurant/juniper-table?people=4&date=2026-12-10&time=19:30";
const confirmation = "https://www.tbdine.com/book/restaurant/juniper-table/confirmation";
const checkoutText = vendor + "\nComplete my reservation\nDec 10, 2026 at 7:30 PM for 4 guests";
const checkoutDigest = createHash("sha256").update(checkoutText).digest("hex");
const quote = vendor + ". Reservation confirmed for 4 guests on Dec 10, 2026 at 7:30 PM. Confirmation code JT-4785.";
const terms = ["No deposit or booking fee."];
const approved = vendor + ", December 10, 2026 at 7:30 PM for four guests. Accept reservation terms and privacy policy. " + terms[0];
const source = "observed-confirmation";
const approval = "58d4708e-46a2-4c47-a724-9fe035beb991";
const wrongApproval = "017665cb-a449-476e-9858-0c0e8d0a3907";
const inputRequest = "personal-checkout:" + approval;
const submitRevision = 6;
const errand = 17;

function toolCard(id, name, payload) {
  return { kind: "tool_card", tool_card: { id, name, status: "done", result_preview: JSON.stringify(payload) } };
}

function receiptCard(text, { url = confirmation, tab = target, generic = false, approvalId = approval,
  requestId = inputRequest, sourceDocument = checkoutDocument, sourceUrl = checkout, sourceDigest = checkoutDigest,
  oversized = false, staleVerification = false, differentWitnessDocument = false } = {}) {
  if (generic) return toolCard(source, "browser_inspect", {
    observation: { url, target_id: tab, document_id: confirmationDocument },
    matches: { items: [{ tag: "body", visible: true, text }] },
  });
  return toolCard(source, "browser_reconcile", { personal_checkout_receipt: {
    approval_id: approvalId,
    request_id: requestId,
    browser_id: browser,
    target_id: tab,
    source_document_id: sourceDocument,
    document_id: confirmationDocument,
    source_url: sourceUrl,
    source_digest: sourceDigest,
    url,
    origin: new URL(url).origin,
    observation_id: "post-dispatch-observation",
    visible_text: oversized ? "x".repeat(160_001) + "\n" + text : text,
    verification: staleVerification ? "tbdine_vendor_confirmation" : "tbdine_direct_submission_confirmation",
    ...(!staleVerification && {witness:{kind:"direct_form_post_redirect_v1",url,
      document_id:differentWitnessDocument ? "another-document" : confirmationDocument,reservation_id:"JT-4785"}}),
  } });
}

function dispatchCard() {
  return toolCard("completed-browser-input", "browser_click", {
    request_id: inputRequest, target_id: target, document_id: checkoutDocument,
    execution_phase: "dispatched", input_dispatched: true, personal_checkout_approval_id: approval,
  });
}

async function booking(t, { reserve = true, mailResult } = {}) {
  const db = journal(":memory:");
  initActions(db);
  t.after(() => db.close());
  const session = "original-vendor-booking";
  const submittedAt = Math.floor(Date.now()/1000) - 120;
  const request = "fixture-owner-booking";
  const turn = createHash("sha256").update(session + ":" + request).digest("hex").slice(0, 32);
  const record = { id: errand, kind: "dinner", request: "Book a table for four at Juniper Table on 2026-12-10 at 7:30 PM",
    session, revision: submitRevision, submission_revision: submitRevision, submission_kind: "book", state: "reconciling" };
  const history = [
    { kind: "decision", revision: 4, note: approved },
    { kind: "approve", revision: 5, note: "Owner approved: " + approved },
    { kind: "submit", revision: submitRevision, note: approved, at: submittedAt },
  ];
  const confirmed = [];
  const mailQueries = [];
  const service = http.createServer(async (incoming, response) => {
    const parts = [];
    for await (const part of incoming) parts.push(part);
    const body = JSON.parse(Buffer.concat(parts));
    response.setHeader("content-type", "application/json");
    if (body.op === "list") return response.end(JSON.stringify({ errands: [record] }));
    if (body.op === "history") return response.end(JSON.stringify({ events: history }));
    if (body.op === "notifications") return response.end(JSON.stringify({
      events: confirmed.length && Number(body.after) < 1 ?
        [{id:1,errand,revision:submitRevision+1,kind:"confirm",note:confirmed[0].note,at:submittedAt+120}] : [],
      unresolved: record.state === "reconciling" ? [{ errand, revision: submitRevision, session, age: 120 }] : [],
    }));
    if (body.op === "confirm") {
      confirmed.push(body);
      record.state = "confirmed";
      return response.end(JSON.stringify({ errand, revision: submitRevision + 1, state: record.state }));
    }
    response.statusCode = 422;
    response.end(JSON.stringify({ error: "Unexpected desk request " + body.op }));
  }).listen(0, "127.0.0.1");
  await once(service, "listening");
  t.after(async () => {
    service.closeAllConnections();
    await new Promise(resolve => service.close(resolve));
  });
  const cfg = { toolToken: randomUUID(), hosted: { token: randomUUID(), origin: "https://desk.example.test",
    instance: "http://127.0.0.1:" + service.address().port } };
  const traces = new Map();
  const eventsFor = (items, eventTurn) => async path => {
    const url = new URL(path, cfg.hosted.origin);
    assert.equal(url.pathname, "/api/sessions/" + session + "/events");
    assert.equal(url.searchParams.get("turn_id"), eventTurn);
    const after = Number(url.searchParams.get("after_sequence"));
    const events = items().map((event, index) => ({ ...event, sequence: index + 1, turn_id: eventTurn }));
    return { events: events.filter(event => event.sequence > after), next_after: events.length };
  };
  const desk = hostedDesk(db, cfg, async (path,payload,method) => {
    if (path === "/api/integrations/gmail/reservation-receipt") {
      mailQueries.push({payload,method});
      return mailResult?.(submittedAt);
    }
    const eventTurn = new URL(path, cfg.hosted.origin).searchParams.get("turn_id");
    return eventsFor(() => traces.get(eventTurn) || [], eventTurn)(path);
  });
  const { lastInsertRowid } = db.prepare("INSERT INTO tasks(request,text,channel,state,turn,session) VALUES(?,?,'imessage','working',?,?)")
    .run(request,record.request,turn,session);
  const task = { id: Number(lastInsertRowid), text: record.request, session, turn };

  const body = { tag: "body", visible: true, text: checkoutText,
    visible_text_sha256: checkoutDigest, selected_checkboxes: ["house-terms"], checkout_material_terms: terms };
  const observation = { matches: { items: [body] },
    observation: { url: checkout, browser_id: browser, target_id: target, document_id: checkoutDocument } };
  const form = checkoutObservation(observation);
  assert.ok(form, "The fixture requires a real saved checkout observation");
  db.prepare("INSERT INTO hosted_checkout_offers VALUES(?,4,?)").run(errand,JSON.stringify(form));
  db.prepare("INSERT INTO hosted_checkout_consents VALUES(?,4,'house-terms')").run(errand);

  const decision = { approval_id: approval, action: "browser_click",
    detail: "browser_click on " + checkout + " using observed control Complete reservation",
    personal_checkout_review: { url: checkout, tab: target, document: checkoutDocument,
      digest: body.visible_text_sha256, checked: ["house-terms"] } };
  const submit = pending => desk.browserSubmission(task, pending, eventsFor(() => [
    toolCard("seen-checkout", "browser_inspect", observation), { kind: "approval_required", payload: pending },
  ], turn));
  if (reserve) {
    const authorization = await submit(decision);
    assert.match(authorization, /^[a-f0-9]{64}$/);
    const stored = db.prepare("SELECT approval FROM hosted_browser_submissions WHERE errand=? AND revision=?")
      .get(errand,submitRevision);
    assert.equal(stored.approval, approval);
  }
  return {
    confirmed, record, mailQueries, submittedAt,
    async settleMail(reference, witnessOverrides = {}) {
      if (reference) await desk.checkoutResult(task, [toolCard("native-click-receipt", "browser_click", {
        input_sent: true, receipt: {
          request_id:inputRequest,target_id:target,document_id:checkoutDocument,state:"returned",action:"click",
          personal_checkout:{approval_id:approval,source_url:checkout,source_digest:checkoutDigest,confirmation:{
            kind:"direct_form_post_redirect_v1",document_id:confirmationDocument,reservation_id:reference,
            url:confirmation+"/"+reference,...witnessOverrides,
          }},
        },
      })]);
      await desk.notifyChanges();
      await desk.notifyChanges();
      return db.prepare("SELECT id,text FROM outbox WHERE id LIKE 'errand-event:%'").all();
    },
    attempted: () => db.prepare("SELECT approval FROM hosted_browser_submissions WHERE errand=? AND revision=?")
      .all(errand,submitRevision).map(row => row.approval),
    repeatClick: () => submit({ ...decision, approval_id: wrongApproval }),
    verify(text, events, op = "confirm") {
      traces.set(turn,events);
      return desk.agent({ session, turn, id: "confirm-vendor", arguments: {
        op, errand, revision: submitRevision, quote: text, source,
      } });
    },
    async verifyLater(text, events) {
      db.prepare("UPDATE tasks SET state='unverified' WHERE id=?").run(task.id);
      await desk.notifyChanges(Date.now());
      const next = db.prepare(`SELECT t.* FROM tasks t JOIN hosted_reconciliation_tasks r ON r.task=t.id
        WHERE r.errand=? AND r.revision=?`).get(errand,submitRevision);
      assert.equal(next.session,session);
      assert.equal(next.channel,"imessage");
      const nextTurn = createHash("sha256").update(session + ":" + next.request).digest("hex").slice(0,32);
      db.prepare("UPDATE tasks SET state='working',turn=? WHERE id=?").run(nextTurn,next.id);
      traces.set(nextTurn,events);
      const scope = await desk.agent({ session, turn: nextTurn, id: "receipt-scope", arguments: { op: "list" } });
      assert.equal(scope.browser_checkout_request,inputRequest);
      await assert.rejects(desk.agent({ session, turn: nextTurn, id: "retry-input",
        arguments: { op: "submit", errand, revision: submitRevision } }), { status: 403 });
      return desk.agent({ session, turn: nextTurn, id: "late-confirm-vendor", arguments: {
        op: "confirm", errand, revision: submitRevision, quote: text, source,
      } });
    },
  };
}

test("only the original browser reference triggers a Gmail-backed confirmation and its single notice", async t => {
  const reference = "JT-" + "A".repeat(54);
  const matching = after => ({
    id:"independently-received-message",received:(after+5)*1000,vendor,reference,status:"confirmed",
    date:"Thu, Dec 10",clock:"7:30 PM",guests:4,
  });
  for (const [name, witnessOverrides, mails, expectedQueries, confirms] of [
    ["exact reference",{},after => [matching(after)],1,true],
    ["same checkout document",{document_id:checkoutDocument},after => [matching(after)],0,false],
    ["wrong Gmail reference",{},after => [{...matching(after),reference:"OTHER-RECEIPT"}],1,false],
    ["later vendor cancellation",{},after => [matching(after),{...matching(after),id:"cancellation",
      status:"cancelled",received:(after+6)*1000}],1,false],
  ]) await t.test(name, async t => {
    const f = await booking(t, {mailResult:after => ({authorizationId:"verified-primary",complete:true,messages:mails(after)})});
    const notices = await f.settleMail(reference,witnessOverrides);
    assert.equal(f.mailQueries.length,expectedQueries);
    assert.equal(f.confirmed.length,Number(confirms));
    assert.equal(notices.length,Number(confirms));
    if (expectedQueries) assert.deepEqual(f.mailQueries[0],{payload:{reference,after:f.submittedAt},method:"POST"});
    if (confirms) {
      assert.equal(f.confirmed[0].source,"gmail:independently-received-message");
      assert.ok(notices[0].text.includes(reference));
    }
  });
});

test("only a fresh receipt with the exact approved venue, date, time, and guests can confirm", async t => {
  const cases = [
    ["a vague confirmation", "Reservation confirmed at 7:30 PM.", {}],
    ["missing date", vendor + ". Reservation confirmed for 4 guests at 7:30 PM. Confirmation code JT-4785.", {}],
    ["missing party", vendor + ". Reservation confirmed on Dec 10, 2026 at 7:30 PM. Confirmation code JT-4785.", {}],
    ["a different named venue on the original site", quote.replace(vendor,"Birch Table"), {}],
    ["a different vendor page on the same site", quote, { url: confirmation.replace("juniper","birch") }],
    ["a different site", quote, { url: "https://unrelated-vendor.example.test/confirmation" }],
    ["a different tab", quote, { tab: "other-booking-tab" }],
    ["a different approval", quote, { approvalId: wrongApproval }],
    ["a different request", quote, { requestId: "personal-checkout:" + wrongApproval }],
    ["a different checkout document", quote, { sourceDocument: "other-checkout-document" }],
    ["a different source checkout", quote, { sourceUrl: checkout.replace("juniper","birch") }],
    ["a different source digest", quote, { sourceDigest: "0".repeat(64) }],
    ["an older DOM-only receipt", quote, { staleVerification: true }],
    ["a witness bound to another document", quote, { differentWitnessDocument: true }],
    ["oversized evidence", quote, { oversized: true }],
    ["a generic observation after dispatch", quote, { generic: true }],
    ["before the recorded dispatch", quote, { before: true, generic: true }],
    ["with no dispatched input", quote, { undispatched: true, generic: true }],
    ["with no reserved attempt", quote, { reserve: false }],
  ];
  for (const [name, text, options] of cases) {
    await t.test("rejects " + name, async t => {
      const f = await booking(t,options);
      const evidence = receiptCard(text, options);
      const events = options.before ? [evidence, dispatchCard()]
        : options.undispatched ? [evidence] : [dispatchCard(), evidence];
      await assert.rejects(f.verify(text,events), error => [400,409].includes(error.status));
      assert.deepEqual(f.confirmed, []);
      assert.equal(f.record.state, "reconciling");
    });
  }
  await t.test("accepts a matching observation after the exact dispatch", async t => {
    const f = await booking(t);
    const visible = quote + "\nThank you for booking.";
    const verified = await f.verify(quote,[dispatchCard(),receiptCard(visible)]);
    assert.equal(verified.state,"confirmed");
    assert.equal(f.confirmed.length,1);
    assert.equal(f.confirmed[0].quote,quote);
    assert.equal(f.confirmed[0].evidence,visible);
    assert.equal(f.confirmed[0].source,"browser-receipt:" + inputRequest);
    assert.equal(f.confirmed[0].revision,submitRevision);
  });
  await t.test("accepts the authoritative receipt after the native click reply was lost", async t => {
    const f = await booking(t);
    const verified = await f.verify(quote,[receiptCard(quote)]);
    assert.equal(verified.state,"confirmed");
    assert.equal(f.confirmed.length,1);
    assert.equal(f.confirmed[0].source,"browser-receipt:" + inputRequest);
  });
  await t.test("accepts the same receipt through the original scoped reconciliation task", async t => {
    const f = await booking(t);
    const verified = await f.verifyLater(quote,[receiptCard(quote)]);
    assert.equal(verified.state,"confirmed");
    assert.equal(f.confirmed.length,1);
    assert.equal(f.confirmed[0].quote,quote);
    assert.equal(f.confirmed[0].source,"browser-receipt:" + inputRequest);
    assert.equal(f.confirmed[0].revision,submitRevision);
  });
  await t.test("unavailable copy cannot release the existing browser attempt for another click", async t => {
    const f = await booking(t);
    const unavailable = vendor + ". No availability for this reservation.";
    await assert.rejects(f.verify(unavailable,[receiptCard(unavailable,{generic:true})],"unavailable"), {status:409});
    await assert.rejects(f.repeatClick(), /check the vendor’s receipt/);
    assert.deepEqual(f.attempted(),[approval]);
    assert.deepEqual(f.confirmed,[]);
    assert.equal(f.record.state,"reconciling");
  });
});

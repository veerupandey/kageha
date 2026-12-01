import assert from "node:assert/strict";
import test from "node:test";
import { matchesBookingOutcome } from "./booking-outcome.mjs";

const book = {kind:"dinner",submission_kind:"book",request:"Book a table for four at Cedar Atrium on 2026-12-10 at 7:30 PM."};
const submission = "Cedar Atrium reservation for 4 guests on 2026-12-10 at 7:30 PM with no booking fee.";
const confirmed = "Cedar Atrium confirmed a reservation for 4 guests on 2026-12-10 at 7:30 PM. Confirmation code CEDAR-412.";
const cancellation = {...book,submission_kind:"cancel",confirmation:confirmed};
const cancelNote = "Cancel the confirmed Cedar Atrium reservation CEDAR-412.";
const sameSubmittedTerms = (expected,evidence) => ["2026-12-10","7:30 PM","4 guests"].every(term=>expected.includes(term)&&evidence.includes(term));
const unavailable = (quote, options={}) => matchesBookingOutcome({op:"unavailable",record:book,submission,
  quote,evidence:quote,matchesDetails:sameSubmittedTerms,...options});
const cancelled = (quote, options={}) => matchesBookingOutcome({op:"cancelled",record:cancellation,submission:cancelNote,
  quote,evidence:quote,matchesDetails:sameSubmittedTerms,...options});

test("a bare sold-out page cannot release the exact booking attempt",()=>{
  const refusal = "We could not book your reservation at Cedar Atrium on 2026-12-10 at 7:30 PM for 4 guests.";
  assert.ok(unavailable(refusal));
  assert.ok(unavailable("Venue: Cedar Atrium\nYour reservation request was declined.\n2026-12-10 at 7:30 PM for 4 guests."));
  for (const quote of [
    "Cedar Atrium is fully booked on 2026-12-10 at 7:30 PM for 4 guests.",
    "No availability at Cedar Atrium on 2026-12-10 at 7:30 PM for 4 guests.",
    refusal.replace("Cedar Atrium","Birch Landing"),
    refusal.replace("4 guests","two guests"),
    refusal.replace("2026-12-10","2026-12-11"),
    refusal.replace("7:30 PM","6:30 PM"),
    "If " + refusal.toLowerCase(),
  ]) assert.equal(unavailable(quote),false,quote);
  assert.equal(unavailable(refusal,{evidence:"Venue: Birch Landing\n"+refusal}),false);
  assert.equal(unavailable(refusal,{evidence:"Sample reservation status\n"+refusal}),false);
  assert.equal(unavailable(refusal,{record:cancellation}),false);
});

test("a delayed cancellation must identify the original confirmed booking and its venue",()=>{
  const receipt = "Venue: Cedar Atrium\nReservation CEDAR-412 has been cancelled.";
  assert.ok(cancelled(receipt,{matchesDetails:()=>assert.fail("the original reference identifies the booking") }));
  assert.ok(cancelled("Venue: Cedar Atrium\nReservation #CEDAR-412\nYour reservation has been cancelled.\nCancellation code CAN-421."));
  for (const quote of [
    receipt.replace("Cedar Atrium","Birch Landing"),
    receipt.replace("CEDAR-412","CEDAR-999"),
    receipt.replace("CEDAR-412","CEDAR-4127"),
    receipt.replace("has been","has not been"),
    receipt.replace("has been cancelled","will be cancelled"),
    "Venue: Cedar Atrium\nYour reservation was cancelled.",
    "Venue: Cedar Atrium\nReservation CEDAR-412 cancellation is pending.",
  ]) assert.equal(cancelled(quote),false,quote);
  assert.equal(cancelled(receipt,{evidence:receipt+"\nOriginal reservation ID: CEDAR-999"}),false);
  assert.equal(cancelled(receipt,{evidence:receipt+"\nVenue: Birch Landing"}),false);
  assert.equal(cancelled(receipt,{record:{...cancellation,submission_kind:"book"}}),false);
  for (const code of ["Reference HAIR-654","Venue code CEDAR-FIXTURE"]) {
    const record={...cancellation,confirmation:confirmed.replace("Confirmation code CEDAR-412",code)};
    assert.ok(cancelled(receipt.replace("CEDAR-412",code.split(" ").at(-1)),{record}));
    assert.equal(cancelled(receipt,{record}),false);
  }
});

test("cancellation without a known reference needs exact original booking terms",()=>{
  const record = {...cancellation,confirmation:confirmed.replace(/ Confirmation code.*$/,"")};
  const receipt = "Venue: Cedar Atrium\nYour reservation for 4 guests on 2026-12-10 at 7:30 PM was cancelled.";
  assert.ok(cancelled(receipt,{record}));
  assert.equal(cancelled(receipt.replace("4 guests","2 guests"),{record}),false);
  assert.equal(cancelled(receipt.replace("7:30 PM","6:30 PM"),{record}),false);
  assert.equal(cancelled("Venue: Cedar Atrium\nYour reservation was cancelled.",{record}),false);
  assert.ok(cancelled(receipt,{record:{...record,confirmation:record.confirmation+" Reference is provided upon request."}}));
});

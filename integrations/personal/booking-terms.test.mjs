import assert from "node:assert/strict";
import test from "node:test";
import { matchesApprovedCheckout, matchesBookingDetails, matchesSubmittedBooking } from "./booking-terms.mjs";

const approved = {vendor:"orto",dates:["Dec 10, 2026","December 10, 2026"],clock:"7:30 PM",guests:"4"};
const confirmed = "Reservation confirmed at Orto on December 10, 2026 at 7:30 p.m. for four guests.";

test("a checkout receipt needs the exact vendor, calendar date, local time, party size and confirmed status", () => {
  for (const quote of [
    confirmed,
    "Your reservation at Orto is confirmed. December 10, 2026 at 7:30 PM for 4 guests.",
    "Orto confirmed a table for 4 on 10 December 2026 at 19:30.",
    "Status: Confirmed\nVenue: Orto\nDate: 2026-12-10\nTime: 19:30\nParty size: 4",
    "Reservation confirmed\nOrto · Dec. 10, 2026 · 7:30 P.M. · 4 guests",
  ]) assert.ok(matchesApprovedCheckout(approved,quote),quote);
  for (const quote of [
    confirmed.replace("Orto", "Porto"),
    confirmed.replace("Orto", "Orto West"),
    "Venue: Cove\n" + confirmed,
    confirmed + " Venue: Cove.",
    "Your reservation at Cove is confirmed. " + confirmed,
    confirmed.replace(" at Orto", ""),
    confirmed.replace("December 10, 2026", "December 11, 2026"),
    confirmed.replace("December 10, 2026", "December 10"),
    confirmed.replace("December 10, 2026", ""),
    confirmed.replace("7:30 p.m.", "7:30 a.m."),
    confirmed.replace("7:30 p.m.", "7:30"),
    confirmed.replace("7:30 p.m.", "19:30 UTC"),
    confirmed.replace("7:30 p.m.", ""),
    confirmed.replace("four guests", "six guests"),
    confirmed.replace("four guests", ""),
    confirmed + " Dec 11, 2026.",
    confirmed + " 8:30 PM.",
    confirmed + " Guests: 6.",
    confirmed.replace("four guests", "4-6 guests"),
    confirmed.replace("for four guests", "Party size: 4 / 6"),
    confirmed + " Date: 2026-12-10.",
    confirmed + " Date: 12/11/2026.",
    confirmed.replace("confirmed", "pending confirmation"),
    confirmed.replace("confirmed", "not confirmed"),
    "Venue: Orto\nNo booking confirmed. 2026-12-10 at 19:30 for 4 guests.",
    "Venue: Orto\nThis booking will be confirmed after approval. 2026-12-10 at 19:30 for 4 guests.",
    "Venue: Orto\nYour reservation at Orto on 2026-12-10 at 19:30 for 4 guests will be confirmed.",
    "Venue: Orto\nConfirmation code ABC-123. 2026-12-10 at 19:30 for 4 guests.",
    "Example reservation confirmed at Orto on 2026-12-10 at 19:30 for 4 guests.",
  ]) assert.equal(matchesApprovedCheckout(approved,quote),false,quote);
});

test("the recognized checkout accepts its venue heading and compact reservation summary", () => {
  const juniper = {...approved,vendor:"juniper table"};
  const details = "Reservation confirmed for 4 guests on Dec 10, 2026 at 7:30 PM. Confirmation code JT-4785.";
  assert.ok(matchesApprovedCheckout(juniper,"Juniper Table. " + details));
  assert.ok(matchesApprovedCheckout(juniper,"Reservation confirmed\nJuniper Table\nDec 10, 2026 · 7:30 PM · 4 guests\nConfirmation code JT-4785."));
});

test("the approved checkout cannot use an invalid disclosed date or tighten the legacy matcher", () => {
  const march = {...approved,dates:["Mar 3, 2026"]};
  assert.equal(matchesApprovedCheckout(march,"Reservation confirmed at Orto on Feb 31, 2026 at 7:30 PM for 4 guests."),false);
  assert.equal(matchesApprovedCheckout({...approved,dates:["Dec 10, 2026","December 11, 2026"]},confirmed),false);
  assert.equal(matchesApprovedCheckout({...approved,dates:[]},confirmed),false);
  assert.equal(matchesBookingDetails("Table for four at Orto on December 10, 2026 at 7:30 PM", "Reservation confirmed at 7:30 PM."),true);
});

test("a new vendor confirmation proves the explicit date, time and party", () => {
  const submitted = "Table for four at Cedar Atrium on December 10, 2026 at 7:30 PM";
  const confirmed = "Reservation confirmed for 4 guests at Cedar Atrium on Dec 10, 2026 at 19:30.";
  assert.equal(matchesSubmittedBooking(submitted,confirmed),true);
  for (const receipt of [
    "Reservation confirmed at Cedar Atrium at 19:30.",
    "Reservation confirmed for 4 guests at 7:30 PM on Thursday.",
    "Reservation confirmed for 4 guests on Dec 11, 2026 at 19:30.",
    "Reservation confirmed for 2 guests at Cedar Atrium on Dec 10, 2026 at 19:30.",
    "Reservation confirmed at Cedar Atrium on Dec 10, 2026 at 19:30.",
    "Reservation confirmed at Cedar Atrium on Dec 10, 2026 at 19:30 or 20:00 for 4 guests.",
  ]) assert.equal(matchesSubmittedBooking(submitted,receipt),false,receipt);
  assert.equal(matchesSubmittedBooking("Haircut Friday at 3 PM","Booked on Dec 11, 2026 at 15:00."),true);
  assert.equal(matchesSubmittedBooking("Haircut Friday at 3 PM","Booked on Dec 10, 2026 at 15:00."),false);
});

test("a reschedule proves the owner's latest slot even when the submitted note mentions the old one", () => {
  const submitted = "Move the table for four from 7:30 PM Thursday to 8 PM Friday.";
  const change = "Friday at 8 PM please";
  assert.equal(matchesSubmittedBooking(submitted,"Reservation rescheduled to Friday at 8 PM for 4 guests.",{change}),true);
  assert.equal(matchesSubmittedBooking(submitted,"Reservation rescheduled to Thursday at 7:30 PM for 4 guests.",{change}),false);
});

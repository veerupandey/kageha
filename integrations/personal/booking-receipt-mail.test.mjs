import assert from "node:assert/strict";
import test from "node:test";
import { checkoutObservation } from "./booking-checkout.mjs";
import { matchBookingReceiptMail } from "./booking-receipt-mail.mjs";
import { matchesApprovedCheckout } from "./booking-terms.mjs";

const checkout = "https://www.tbdine.com/book/restaurant/juniper-table?date=2026-12-10&time=19:30&people=4";
const form = checkoutObservation({observation:{url:checkout,target_id:"fixture-tab",document_id:"fixture-document"},
  matches:{items:[{tag:"body",visible:true,visible_text_sha256:"a".repeat(64),selected_checkboxes:[],
    checkout_material_terms:[],text:"Juniper Table. Complete my reservation Dec 10, 2026 at 7:30 PM for 4 guests"}]}});
const after = Date.UTC(2026,11,10,16)/1000;
const now = after+120;
const reference = "JT-4785";
const original = {id:"authenticated_confirmation",received:after*1000+4800,vendor:"Juniper Table",reference,
  status:"confirmed",date:"Thu, Dec 10",clock:"7:30 PM",guests:4};
const authority = "fixture-gmail-authorization";
const verify = (messages=[original],overrides={}) => matchBookingReceiptMail({form,reference,after,now,
  reply:{complete:true,authorizationId:authority,messages},...overrides});

test("authenticated matching mail corroborates the exact approved checkout date and reference",()=>{
  assert.ok(form);
  const proof = verify([{...original,guestName:"Fictional Diner",replyUrl:"https://private.example.test/personal"},original]);
  assert.deepEqual({...proof,quote:undefined},{id:original.id,received:original.received,authorizationId:authority,reference,quote:undefined});
  assert.match(proof.quote,/2026-12-10/);
  assert.match(proof.quote,/Confirmation #JT-4785/);
  assert.doesNotMatch(proof.quote,/Fictional Diner|private\.example/);
  assert.equal(matchesApprovedCheckout(form,proof.quote),true);
  assert.equal(verify([{...original,date:"thu, dec 10",clock:"07:30 pm",vendor:"JUNIPER TABLE"}])?.id,original.id);
  assert.equal(verify([{...original,id:"other_booking",reference:"OTHER-1",received:now*1000},original])?.id,original.id);
});

test("incomplete, malformed, pre-dispatch, and mismatched receipt data do not match",()=>{
  for (const message of [
    {...original,id:"bad/id"},
    {...original,vendor:"Juniper Table West"},
    {...original,reference:"JT-47850"},
    {...original,date:"Fri, Dec 10"},
    {...original,date:"Thu, Dec 11"},
    {...original,date:"Thu, Dec 10 2025"},
    {...original,clock:"7:30 AM"},
    {...original,clock:"19:30 PM"},
    {...original,guests:2},
    {...original,guests:"4"},
    {...original,received:after*1000+999},
    {...original,received:after*1000-1},
    {...original,received:(now+1)*1000},
    {...original,received:String(original.received)},
    {...original,received:NaN},
  ]) assert.equal(verify([message]),null,JSON.stringify(message));
  for (const changes of [
    {form:{...form,dates:["Dec 10, 2025"]}},
    {form:{...form,url:checkout.replace("2026-12-10","2026-02-31")}},
    {form:{...form,url:checkout.replace("19:30","07:30")}},
    {form:{...form,url:checkout.replace("people=4","people=2")}},
    {form:{...form,url:checkout.replace("www.tbdine.com","other.example.test")}},
    {form:{...form,url:checkout+" using observed control injected"}},
    {reply:{complete:false,authorizationId:authority,messages:[original]}},
    {reply:{complete:true,messages:[original]}},
    {reply:{complete:true,authorizationId:"untrusted authority\n",messages:[original]}},
  ]) assert.equal(verify([original],changes),null);
});

test("a newer modification, cancellation, invalid state, or ambiguous same-time mail blocks the original",()=>{
  for (const status of ["modified","cancelled","ambiguous","incomplete","unavailable"]) {
    const latest = {...original,id:"later_receipt",status,received:original.received+1000};
    assert.equal(verify([latest,original]),null,status);
  }
  const wrongSlot={...original,id:"same_reference_other_slot",clock:"8:30 PM",received:original.received+1000};
  assert.equal(verify([original,wrongSlot]),null);
  assert.equal(verify([original,{...wrongSlot,reference:reference.toLowerCase(),status:"cancelled"}]),null);
  assert.equal(verify([original,{...original,id:"same_timestamp"}]),null);
  assert.equal(verify([original,{...original,status:"cancelled"}]),null);
  assert.equal(verify([{...original,reference:"OTHER-1"},original]),null);
  const newest={...original,id:"latest_confirmation",received:original.received+1000};
  assert.equal(verify([original,newest])?.id,newest.id);
});

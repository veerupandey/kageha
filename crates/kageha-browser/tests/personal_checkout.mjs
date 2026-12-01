// Chromium reaches a disposable TLS merchant through a proxy that rejects external traffic.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomUUID, X509Certificate } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import path from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { chromium } from "../../../integrations/personal/node_modules/playwright-core/index.mjs";

const binary = process.env.KAGEHA_BROWSER_BIN;
assert(binary,"Set KAGEHA_BROWSER_BIN to the native browser daemon under test");
const chrome = process.env.CHROMIUM_BIN || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const root = fs.mkdtempSync("/tmp/kageha-checkout-");
fs.chmodSync(root,0o700);
const host = "www.tbdine.com";
const route = "/book/restaurant/fixture-restaurant";
const canonicalUrl = "https://"+host+route+"?date=2026-12-04&time=19:30&people=4";
const receiptUrl = "https://"+host+route+"/confirmation/FIXTURE123";
const receiptHtml = `<main data-reservation-confirmation><h1>Reservation confirmed</h1>
  <p>Fixture Restaurant · December 4, 2026 at 7:30 PM · 4 guests</p><p>Confirmation code FIXTURE123</p></main>`;
const log = path.join(root,"daemon.log");
const state = path.join(root,"state");
const submitted = [];
const submissionTimings = [];
const viewedRevision = new Set();
const fixtureRequests = [];
let fee = 70, offers = false, revision = 0;
let checkoutResponseDelay = 0;
let proxy, daemon, client, chromiumConnection, vendor, wrapper;
const sockets = new Set();

const body = `<title>Fixture restaurant</title>
  <h1>Fixture Restaurant</h1>
  <p>Complete my reservation</p>
  <p>Dec 4, 2026 at 7:30 PM for 4 guests</p>
  <p>${"Venue information. ".repeat(58)}</p>
  <p>Booking fee<br><span id="price">CAD 70</span><br>Per reservation</p>
  <p>Cancellation fee<br>CAD 20<br>Within 24 hours of the reservation</p>
  <form id="reservation-form" method="post" action="${canonicalUrl.replaceAll("&","&amp;")}">
    <input id="charged-fee" name="fee" type="hidden" value="CAD 70">
    <label><input id="house-terms" type="checkbox" required checked>Accept reservation terms</label>
    <label><input id="offers" name="offers" type="checkbox">Receive marketing offers</label>
    <button id="submit" type="submit">Complete reservation</button>
    <button id="alias" type="submit">Finish checkout</button>
  </form>
  <script>
    const visiblePrice = document.querySelector('#price');
    const choices = document.querySelector('#offers');
    window.setInterval(async () => {
      const value = await fetch('/state').then(response => response.json());
      if (visiblePrice.dataset.revision === String(value.revision)) return;
      visiblePrice.dataset.revision = String(value.revision);
      visiblePrice.textContent = 'CAD ' + value.fee;
      document.querySelector('#charged-fee').value = visiblePrice.textContent;
      choices.checked = value.offers;
      await fetch('/seen?revision='+value.revision,{method:'POST'});
    },40);
  </script>`;

const escape = value => "'" + value.replaceAll("'","'\\''") + "'";
let browser, tab, authority;
const pages = new Map();

async function until(check, reason) {
  const deadline = Date.now()+10_000;
  while (Date.now() < deadline) {
    const value = await check();
    if (value) return value;
    await delay(35);
  }
  throw Error(reason+" timed out");
}

function ok(reply) {
  assert.equal(reply.status,"ok",JSON.stringify(reply));
  return reply.result;
}

async function connect(workspace="fixture") {
  const info = JSON.parse(fs.readFileSync(path.join(state,"daemon.json"),"utf8"));
  const socket = net.createConnection(path.join(state,"control.sock"));
  await once(socket,"connect");
  const reader = createInterface({input:socket});
  const lines = reader[Symbol.asyncIterator]();
  let epoch = null;
  async function call(method,params={},grant=null,id=randomUUID().replaceAll("-",""),deadlineMs=10_000) {
    socket.write(JSON.stringify({
      protocol_version:1,request_id:id,instance_id:info.instance_id,application_id:info.application_id,
      state_root:info.state_root,workspace_id:workspace,client_id:"agent",service_epoch:epoch,
      deadline_ms:Date.now()+deadlineMs,expected_binding:null,authority:grant,method,params,
    })+"\n");
    const reply = JSON.parse((await lines.next()).value);
    assert.equal(reply.request_id,id);
    return reply;
  }
  epoch = (await call("handshake",{token:fs.readFileSync(path.join(state,"auth.token"),"utf8")})).service_epoch;
  assert(epoch);
  return {call,epoch,close(){reader.close();socket.destroy();}};
}

async function startDaemon() {
  const fd = fs.openSync(log,"a",0o600);
  try {
    daemon = spawn(binary,["--state-dir",state,"--instance-id","personal-checkout","--application-id","fixture",
      "--standalone","on","--persist-private","on","--chromium",wrapper],{stdio:["ignore",fd,fd]});
  } finally { fs.closeSync(fd); }
  await until(()=>{
    assert.equal(daemon.exitCode,null);
    return fs.existsSync(path.join(state,"daemon.json")) && fs.existsSync(path.join(state,"control.sock"));
  },"Daemon startup");
  return connect();
}

async function stopDaemon() {
  if (daemon && daemon.exitCode===null && daemon.signalCode===null) {
    const exited = once(daemon,"exit");
    daemon.kill();
    await exited;
  }
}

async function readCheckout() {
  const {binding_id} = ok(await client.call("browser_selection"));
  const result = ok(await client.call("query_tab",{
    selection:{browser_id:browser,target_id:tab,binding_id},selector:"body",limit:1,
  }));
  const body = result.matches.items[0];
  return {review:{url:result.observation.url,document:result.observation.tab_document_id,
    digest:body.visible_text_sha256,checked:body.selected_checkboxes},body};
}

async function mutate(nextFee, nextOffers) {
  fee = nextFee;
  offers = nextOffers;
  revision += 1;
  await until(()=>viewedRevision.has(revision),"Chromium checkout change");
}

async function attempt(requestId, proof, button="submit", deadlineMs=10_000) {
  const snapshot = ok(await client.call("observe_tab",{browser_id:browser,target_id:tab,compact:false}));
  const control = snapshot.controls.find(control=>control.id===button);
  assert(control,"The fixture's final button was not observed");
  return client.call("click_observed",{
    browser_id:browser,target_id:tab,observation_id:snapshot.observation_id,target:control.ref,
    ...(proof && {personal_checkout_review:proof}),
  },authority,requestId,deadlineMs);
}

async function reconcile(requestId) {
  const snapshot = ok(await client.call("observe_tab",{browser_id:browser,target_id:tab,compact:false}));
  return client.call("reconcile_click",{
    browser_id:browser,target_id:tab,observation_id:snapshot.observation_id,request_id:requestId,personal_checkout:true,
  },authority);
}

async function selectTab(target) {
  const {binding_id} = ok(await client.call("browser_selection"));
  ok(await client.call("select_tab",{browser_id:browser,target_id:target,binding_id}));
  tab = target;
}

async function assertHeld(reply, code, receipt) {
  assert.equal(reply.error?.code,code,JSON.stringify(reply));
  assert.equal(reply.execution_phase,"not_dispatched");
  assert.deepEqual(submitted,[]);
  if (receipt) {
    const result = ok(await client.call("action_receipt",{request_id:reply.request_id}));
    assert.equal(result.receipt.state,"not_dispatched");
  }
}

try {
  const certPath = path.join(root,"fixture.crt"), keyPath = path.join(root,"fixture.key");
  execFileSync("openssl",["req","-new","-x509","-newkey","rsa:2048","-nodes","-days","2",
    "-subj","/CN="+host,"-addext","subjectAltName=DNS:"+host,"-keyout",keyPath,"-out",certPath],{stdio:"ignore"});
  const cert = fs.readFileSync(certPath);
  const pin = createHash("sha256").update(new X509Certificate(cert).publicKey.export({type:"spki",format:"der"})).digest("base64");
  vendor = https.createServer({key:fs.readFileSync(keyPath),cert},async (request,response)=>{
    const url = new URL(request.url,"https://"+host);
    if (fixtureRequests.length < 8) fixtureRequests.push(url.pathname);
    response.setHeader("cache-control","no-store");
    if (request.headers.host !== host) return response.writeHead(403).end();
    if (url.href===canonicalUrl && request.method==="POST") {
      const parts = [];
      for await (const part of request) parts.push(part);
      const form = new URLSearchParams(Buffer.concat(parts).toString());
      submitted.push({fee:form.get("fee"),offers:String(form.has("offers"))});
      const timing = {received:performance.now(), responded:null};
      submissionTimings.push(timing);
      if (checkoutResponseDelay) await delay(checkoutResponseDelay);
      timing.responded=performance.now();
      return response.writeHead(303,{location:receiptUrl}).end();
    }
    if (request.method==="GET" && url.href===canonicalUrl) {
      return response.writeHead(200,{"content-type":"text/html"}).end(body);
    }
    if (request.method==="GET" && [new URL(receiptUrl).pathname,"/unrelated"].includes(url.pathname)) {
      return response.writeHead(200,{"content-type":"text/html"}).end(receiptHtml);
    }
    if (url.pathname==="/state" && request.method==="GET") {
      return response.writeHead(200,{"content-type":"application/json"}).end(JSON.stringify({fee,offers,revision}));
    }
    if (url.pathname==="/seen" && request.method==="POST") {
      viewedRevision.add(Number(url.searchParams.get("revision")));
      return response.writeHead(204).end();
    }
    response.writeHead(404).end();
  }).listen(0,"127.0.0.1");
  await once(vendor,"listening");
  proxy = http.createServer((_request,response)=>response.writeHead(403).end());
  proxy.on("connect",(request,socket,head)=>{
    socket.on("error",()=>socket.destroy());
    if (request.url!==host+":443") return socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
    const tunnel=net.connect(vendor.address().port,"127.0.0.1",()=>{
      socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
      if (head.length) tunnel.write(head);
      socket.pipe(tunnel).pipe(socket);
    });
    tunnel.on("error",()=>socket.destroy());
    tunnel.on("close",()=>socket.destroy());
    socket.on("close",()=>tunnel.destroy());
  });
  for (const server of [vendor,proxy]) {
    server.on("clientError",(_error,socket)=>socket.destroy());
    server.on("connection",socket=>{
      sockets.add(socket);
      socket.on("close",()=>sockets.delete(socket));
    });
  }
  proxy.listen(0,"127.0.0.1");
  await once(proxy,"listening");
  wrapper = path.join(root,"chromium");
  const chromiumLog = path.join(root,"chromium.log");
  fs.writeFileSync(wrapper,"#!/bin/sh\nexec "+escape(chrome)+" --use-mock-keychain --password-store=basic --disable-background-networking "+
    escape("--proxy-server=http://127.0.0.1:"+proxy.address().port)+" "+
    escape("--ignore-certificate-errors-spki-list="+pin)+' "$@" 2>'+escape(chromiumLog)+"\n",{mode:0o700});
  client = await startDaemon();
  browser = ok(await client.call("launch_browser")).browser_id;
  const debuggingUrl = await until(()=>fs.existsSync(chromiumLog) &&
    /DevTools listening on (ws:\/\/127\.0\.0\.1:\d+\/devtools\/browser\/[\w-]+)/.exec(fs.readFileSync(chromiumLog,"utf8"))?.[1], "Local Chromium route fixture");
  chromiumConnection = await chromium.connectOverCDP(debuggingUrl);
  const context = chromiumConnection.contexts()[0];
  await context.route("https://outside.example/**", routeRequest=>routeRequest.fulfill({contentType:"text/html",body:receiptHtml}));
  const openCheckout = async () => {
    const observedPage = context.waitForEvent("page");
    const target = ok(await client.call("open_tab",{browser_id:browser,url:"about:blank"})).target_id;
    const page = await observedPage;
    await page.goto(canonicalUrl,{waitUntil:"domcontentloaded",timeout:8000});
    pages.set(target,page);
    return target;
  };
  tab = await openCheckout();
  await until(()=>viewedRevision.has(0),"Chromium fixture page");
  const observed = await until(async ()=>{
    const result = await readCheckout().catch(()=>null);
    return result?.review.digest && result;
  },"Chromium checkout read");
  authority = ok(await client.call("claim_control",{ttl_ms:60000})).authority;
  assert.equal(observed.review.url,canonicalUrl);
  assert.equal(observed.body.text_truncated,true);
  assert.doesNotMatch(observed.body.text,/CAD 70/);
  assert.equal(observed.review.digest.length,64);
  assert(observed.review.document,"The checkout review lacks the native document identity");
  assert.deepEqual(observed.review.checked,["house-terms"]);
  for (const line of ["Booking fee","CAD 70","Per reservation","Cancellation fee","CAD 20","Within 24 hours of the reservation"])
    assert(observed.body.checkout_material_terms.includes(line),line);
  const ownerReview = observed.review;
  const requestId = () => "personal-checkout:"+randomUUID();

  await assertHeld(await attempt("missing-proof"),"personal_checkout_review_required");
  await assertHeld(await attempt("alternate-submit-label",undefined,"alias"),"personal_checkout_review_required");
  await assertHeld(await attempt(requestId(),{...ownerReview,digest:"bad"}),"invalid_personal_checkout_review");
  await assertHeld(await attempt("bad-request-binding",ownerReview),"invalid_personal_checkout_review");
  for (const key of ["Enter","Space"]) {
    const snapshot = ok(await client.call("observe_tab",{browser_id:browser,target_id:tab,compact:false}));
    await assertHeld(await client.call("press_observed",{
      browser_id:browser,target_id:tab,observation_id:snapshot.observation_id,key,
    },authority),"personal_checkout_review_required");
  }
  await mutate(95,false);
  const changedPrice = await readCheckout();
  assert.equal(changedPrice.review.document,ownerReview.document);
  assert.notEqual(changedPrice.review.digest,ownerReview.digest);
  const staleAttempt = requestId();
  await assertHeld(await attempt(staleAttempt,ownerReview),"personal_checkout_changed",true);

  await mutate(70,true);
  const changedConsent = await readCheckout();
  assert.equal(changedConsent.review.digest,ownerReview.digest);
  assert.deepEqual(changedConsent.review.checked,["house-terms","offers"]);
  await assertHeld(await attempt(requestId(),ownerReview),"personal_checkout_changed",true);

  await mutate(70,false);
  const originalTab = tab;
  tab = await openCheckout();
  const duplicate = await until(async()=>{
    const result = await readCheckout().catch(()=>null);
    return result?.review.digest && result;
  },"Duplicate checkout");
  assert.notEqual(duplicate.review.document,ownerReview.document);
  const duplicateTab = tab;
  await assertHeld(await attempt(requestId(),ownerReview),"personal_checkout_changed",true);

  await selectTab(originalTab);
  const page = pages.get(tab);
  await page.evaluate(html=>document.body.insertAdjacentHTML("beforeend",html),receiptHtml);
  const alreadyVisible = (await readCheckout()).review;
  await assertHeld(await attempt(requestId(),alreadyVisible),"personal_checkout_confirmation_already_visible",true);
  await page.evaluate(()=>document.querySelector('[data-reservation-confirmation]').remove());
  const approved = requestId();
  const clickReply = await attempt(approved,ownerReview);
  assert.equal(clickReply.execution_phase,"partial");
  const dispatched = ok(clickReply);
  assert.equal(dispatched.receipt.request_id,approved);
  assert.equal(dispatched.receipt.state,"returned");
  assert.equal(dispatched.verification,"awaiting_site_confirmation");
  assert.equal(dispatched.personal_checkout_receipt,undefined);
  await until(()=>submitted.length===1,"Unchanged checkout dispatch");
  assert.equal((await reconcile(staleAttempt)).error?.code,"personal_checkout_receipt_mismatch");
  await pages.get(duplicateTab).goto(receiptUrl,{waitUntil:"domcontentloaded"});
  await selectTab(duplicateTab);
  assert.equal((await reconcile(approved)).error?.code,"personal_checkout_receipt_mismatch");
  await selectTab(originalTab);
  const proof = ok(await reconcile(approved)).personal_checkout_receipt;
  assert.equal(proof.approval_id,approved.split(":")[1]);
  assert.equal(proof.request_id,approved);
  assert.equal(proof.browser_id,browser);
  assert.equal(proof.target_id,tab);
  assert.equal(proof.source_document_id,ownerReview.document);
  assert.equal(proof.source_digest,ownerReview.digest);
  assert.notEqual(proof.document_id,ownerReview.document);
  assert.equal(proof.source_url,canonicalUrl);
  assert.equal(proof.origin,"https://"+host);
  assert.equal(proof.url,receiptUrl);
  assert.equal(proof.verification,"tbdine_direct_submission_confirmation");
  assert.deepEqual(proof.witness,{kind:"direct_form_post_redirect_v1",url:receiptUrl,document_id:proof.document_id,reservation_id:"FIXTURE123"});
  assert.deepEqual(dispatched.receipt.personal_checkout,{approval_id:approved.split(":")[1],source_url:canonicalUrl,
    source_digest:ownerReview.digest,confirmation:proof.witness});
  assert(proof.observation_id);
  assert.match(proof.visible_text,/Fixture Restaurant.*December 4, 2026.*4 guests/);
  const previousEpoch=client.epoch;
  client.close();
  await stopDaemon();
  client = await startDaemon();
  assert.notEqual(client.epoch,previousEpoch);
  const restored=ok(await client.call("browser_selection"));
  assert.equal(restored.browser_id,browser);
  assert.equal(restored.target_id,tab);
  authority = ok(await client.call("claim_control",{ttl_ms:60000})).authority;
  assert.deepEqual(ok(await reconcile(approved)).personal_checkout_receipt.witness,proof.witness);
  for (const url of ["https://"+host+"/unrelated","https://outside.example/confirmation",receiptUrl]) {
    await page.goto(url,{waitUntil:"domcontentloaded"});
    assert.equal((await reconcile(approved)).error?.code,"postcondition_unobserved");
  }
  await page.goto(canonicalUrl,{waitUntil:"domcontentloaded"});
  assert.equal((await attempt(approved,(await readCheckout()).review)).error?.code,"action_already_recorded");

  const inertTab = await openCheckout();
  await selectTab(inertTab);
  const inert = pages.get(inertTab);
  await inert.evaluate(()=>document.querySelector('form').addEventListener('submit', event=>event.preventDefault()));
  const inertId = requestId();
  const inertReview = (await readCheckout()).review;
  const inertStarted = performance.now();
  const inertResult = ok(await attempt(inertId,inertReview));
  assert(performance.now()-inertStarted < 3500,"An inert click waited for the full wire deadline");
  assert.equal(inertResult.receipt.state,"returned");
  assert.equal(inertResult.receipt.personal_checkout.confirmation,undefined);
  await inert.goto(receiptUrl,{waitUntil:"domcontentloaded"});
  assert.equal((await reconcile(inertId)).error?.code,"postcondition_unobserved");
  assert.deepEqual(submitted,[{fee:"CAD 70",offers:"false"}]);

  for (const responseDelay of [2100,5500]) {
    checkoutResponseDelay = responseDelay;
    await selectTab(await openCheckout());
    const delayedApproval = requestId();
    const count = submitted.length;
    const review = (await readCheckout()).review;
    const waiting = attempt(delayedApproval,review);
    if (responseDelay===5500) {
      const independent = await connect("independent-fixture");
      try {
        await until(()=>submitted.length===count+1,"Expected long checkout POST");
        const granted = await until(async ()=>{
          const reply = await independent.call("claim_control",{ttl_ms:60000});
          if (reply.status==="ok") return reply.result.authority;
          assert.equal(reply.error?.code,"action_control_busy");
          return null;
        },"Independent workspace action control");
        assert.equal(submissionTimings.at(-1).responded,null,"The independent owner was blocked on another merchant");
        assert.equal(ok(await independent.call("release_control",{},granted)).released,true);
      } finally {
        independent.close();
      }
    }
    const result = ok(await waiting);
    assert.equal(submitted.length,count+1);
    const timing = submissionTimings.at(-1);
    await pages.get(tab).waitForURL(receiptUrl,{waitUntil:"domcontentloaded"});
    assert(timing.responded-timing.received >= responseDelay-20);
    assert(result.receipt.personal_checkout.confirmation,
      "The exact merchant redirect arrived before the caller deadline, but the dispatch lost its witness");
    const delayed = ok(await reconcile(delayedApproval)).personal_checkout_receipt;
    assert.equal(delayed.request_id,delayedApproval);
    assert.equal(delayed.target_id,tab);
    assert.deepEqual(delayed.witness,result.receipt.personal_checkout.confirmation);
    assert.deepEqual(delayed.witness,{kind:"direct_form_post_redirect_v1",url:receiptUrl,
      document_id:delayed.document_id,reservation_id:"FIXTURE123"});
  }

  checkoutResponseDelay = 2250;
  await selectTab(await openCheckout());
  const boundedTab = pages.get(tab);
  const beforeShort = submitted.length;
  const boundedProof = (await readCheckout()).review;
  const expired = requestId();
  const neverSent = await attempt(expired,boundedProof,"submit",40);
  assert.equal(neverSent.execution_phase,"not_dispatched");
  assert.equal(neverSent.error?.code,"deadline_exceeded");
  assert.equal((await client.call("action_receipt",{request_id:expired})).error?.code,"action_receipt_missing");
  assert.equal(submitted.length,beforeShort);

  const boundedApproval = requestId();
  const cancelling = await connect();
  const deadlineStarted = performance.now();
  const boundedClick = attempt(boundedApproval,boundedProof,"submit",1100);
  try {
    await until(()=>submitted.length===beforeShort+1,"One exact POST before the wire deadline");
    const cancel = await cancelling.call("cancel",{request_id:boundedApproval});
    assert.equal(cancel.error?.code,"cancellation_target_unknown");
    const reply = await boundedClick;
    assert(performance.now()-deadlineStarted < 1850,"Short caller deadline was not honored");
    assert(
      reply.execution_phase==="partial" || (reply.execution_phase==="uncertain" && reply.error?.code==="action_outcome_uncertain"),
      JSON.stringify(reply),
    );
    const {receipt} = ok(await client.call("action_receipt",{request_id:boundedApproval}));
    assert.equal(receipt.state,"returned");
    assert.equal(receipt.personal_checkout.confirmation,undefined);
    await boundedTab.waitForURL(receiptUrl,{waitUntil:"domcontentloaded"});
    assert.equal((await reconcile(boundedApproval)).error?.code,"postcondition_unobserved");
    await boundedTab.goto(canonicalUrl,{waitUntil:"domcontentloaded"});
    const repeatedReview = (await readCheckout()).review;
    const duplicate = await attempt(boundedApproval,repeatedReview);
    assert.equal(duplicate.error?.code,"action_already_recorded");
    const blocked = await attempt(requestId(),repeatedReview);
    assert.equal(blocked.error?.code,"action_receipt_pending");
    assert.equal(submitted.length,beforeShort+1);
  } finally {
    cancelling.close();
    await boundedClick.catch(()=>{});
  }

  console.log(JSON.stringify({changedTermsHeld:true,changedConsentsHeld:true,documentBound:true,keyboardHeld:true,
    alternateSubmitHeld:true,unchangedTermsSubmittedOnce:true,preexistingReceiptHeld:true,wrongOriginHeld:true,
    wrongTabHeld:true,exactApprovalReceiptVerified:true,independentReceiptHeld:true,reloadedReceiptHeld:true,
    daemonRestartRecovered:true,delayedDirectWitness:true,slowDirectWitness:true,independentWorkspaceWritable:true,shortDeadlineHeld:true,
    preDispatchDeadlinePreventedPost:true,postDeadlineDidNotReplay:true,realChromium:true}));
} catch (error) {
  if(fs.existsSync(log)) console.error(fs.readFileSync(log,"utf8").slice(-2000));
  const chromiumLog = path.join(root,"chromium.log");
  if(fs.existsSync(chromiumLog)) console.error(fs.readFileSync(chromiumLog,"utf8").slice(-1200));
  const selection = browser && await client?.call("list_tabs",{browser_id:browser}).catch(error=>({error:String(error)}));
  console.error(JSON.stringify({fixtureRequests,viewedRevision:[...viewedRevision],
    selectionError:selection?.error,urls:selection?.result?.tabs?.map(({url,title})=>({url,title}))}));
  throw error;
} finally {
  client?.close();
  if (chromiumConnection) {
    const devtools=await chromiumConnection.newBrowserCDPSession().catch(()=>null);
    await devtools?.send("Browser.close").catch(()=>{});
    await chromiumConnection.close().catch(()=>{});
  }
  await stopDaemon();
  for (const socket of sockets) socket.destroy();
  for (const server of [vendor,proxy]) if (server?.listening) await new Promise(resolve=>server.close(resolve));
  fs.rmSync(root,{recursive:true,force:true,maxRetries:3,retryDelay:80});
}

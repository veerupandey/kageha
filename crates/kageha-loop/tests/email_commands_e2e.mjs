// Isolated backend, model and two Gmail accounts. No live mailbox is contacted.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { EventEmitter, once } from "node:events";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { journal } from "../../../integrations/personal/assistant.mjs";
import { backend } from "../../../integrations/personal/runtime.mjs";
import { createService } from "../../../integrations/personal/server.mjs";
import { canSendGmailWhatsApp } from "../../../integrations/personal/gmail-delivery.mjs";
import { linkedWhatsApp } from "../../../integrations/whatsapp-qr/personal.mjs";

const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-email-commands-"));
const binary = process.env.KAGEHA_LOOP_BIN || path.resolve("target/debug/kageha-loop");
const token = "gmail-command-fixture-server-bearer-token";
const toolToken = "gmail-command-fixture-personal-tool-token";
const bridgeToken = "gmail-command-fixture-imessage-bridge-token";
const owner = "owner@example.test";
const mailbox = "kageha@example.test";
const reader = "reader@example.test";
const gmail = "/api/integrations/gmail";
const route = "/api/email-commands";
const thread = "fixture-inbox-thread";
const handoffOnly = process.argv.includes("--channel-handoff");
const telegramUpdates = [], telegramSends = [];
let loseHandoffReceipt = false;
const approvalThread = "fixture-approval-thread";
const pdfReports = process.env.KAGEHA_TEST_REPORT_PDF === "1";
const videoReports = process.env.KAGEHA_TEST_REPORT_MEDIA === "1";
const studyFiles = ["01-company-interview.pdf", "02-solutions-handbook.pdf", "03-concepts-guide.pdf",
  "04-architecture-atlas.pdf", "05-architecture-diagrams.pdf"];
const studySummary = "# Fixture study pack\n\nPractice tracing a customer request from intake to a verified answer.";
const studyDiagram = title => "```report-figure\n" + JSON.stringify({kind:"flow",title,
  source:"https://example.test/product",illustrative:true,
  entries:[{label:"Intake",detail:"Accept the request."},{label:"Identity",detail:"Read allowed scope."},
    {label:"Plan",detail:"Choose an approved metric."},{label:"Compile",detail:"Check the requested query."},
    {label:"Warehouse",detail:"Read aggregate counts."},{label:"Answer",detail:"Return the rate and provenance."}],
  exception:{from:4,label:"Access denied",detail:"Stop execution and explain the allowed alternative."},
}) + "\n```";
const videoGate = path.join(root,"video-ready");
const semanticMail = process.env.KAGEHA_TEST_MAIL_SEMANTIC === "1";
const log = path.join(root,"backend.log");
const sent = new Map(), inbox = new Map(), delivered = new Map();
const events = [], sends = [], mainPrompts = [];
let app, base, provider, raised, env, account, expireHistory = false;
let gateway, gatewayOrigin, personalDb;

const collect = async req => {
  const chunks = [];
  for await (const chunk of req) chunks.push(chunk);
  return Buffer.concat(chunks).toString();
};
function fixtureMessage(id, rfcId, text, {from=owner, to=mailbox, inReplyTo, subject="Fixture mail command",
  threadId=thread, label="INBOX", file, html=false} = {}) {
  const headers = {From:from, To:to, Subject:subject, "Message-ID":rfcId};
  if (inReplyTo) headers["In-Reply-To"] = inReplyTo;
  const body = {mimeType:html ? "text/html" : "text/plain",
    body:{data:Buffer.from(text).toString("base64url"),size:Buffer.byteLength(text)}};
  const payload = file ? {mimeType:"multipart/mixed",parts:[body,
    {mimeType:"text/plain",filename:"note.txt",body:{data:Buffer.from(file).toString("base64url"),size:Buffer.byteLength(file)}}]}
    : body;
  return {id,threadId,internalDate:String(Date.now()+100),labelIds:[label],
    payload:{...payload,headers:Object.entries(headers).map(([name,value])=>({name,value}))}};
}
function incoming(text, {id="incoming-"+(events.length+1), rfcId=`<${id}@example.test>`, different,
  originalFile, originalTo, file, createSent=true, ...details} = {}) {
  inbox.set(id,fixtureMessage(id,rfcId,text,{...details,file}));
  if (createSent) {
    const sentId = "sent-" + id;
    sent.set(sentId,fixtureMessage(sentId,rfcId,different ?? text,
      {...details,to:originalTo ?? details.to,file:originalFile ?? file,label:"SENT",threadId:"owner-side-thread"}));
  }
  events.push(id);
  return id;
}
function pastedScreenshot(id, text, image, sentImage = image) {
  const rfcId = `<${id}@example.test>`;
  const contentId = "<fixture-screenshot>";
  const withImage = (message, data, disposition) => {
    const plain = {mimeType:"text/plain",body:message.payload.body};
    const html = {mimeType:"text/html",body:{data:Buffer.from(`<p>${text}</p><img src="cid:fixture-screenshot">`).toString("base64url")}};
    message.payload = {mimeType:"multipart/related",headers:message.payload.headers,parts:[
      {mimeType:"multipart/alternative",parts:[plain,html]},
      {mimeType:"image/png",filename:"screenshot.png",body:{data:data.toString("base64url"),size:data.length},
        headers:[{name:"Content-ID",value:contentId},{name:"Content-Disposition",value:disposition}]},
    ]};
    return message;
  };
  inbox.set(id,withImage(fixtureMessage(id,rfcId,text),image,"inline"));
  const sentId = "sent-"+id;
  sent.set(sentId,withImage(fixtureMessage(sentId,rfcId,text,{label:"SENT",threadId:"owner-side-thread"}),
    sentImage,"attachment"));
  events.push(id);
  return id;
}
function tool(name,args) {
  return {role:"assistant",content:null,tool_calls:[{id:"fixture-"+name,type:"function",
    function:{name,arguments:JSON.stringify(args)}}]};
}
const model = http.createServer(async (req,res) => {
  try {
    const {messages,tools} = JSON.parse(await collect(req));
    const latest = messages.filter(row=>row.role==="user").at(-1)?.content;
    let reply = {role:"assistant",content:"Fixture result."};
    if (latest === "Prepare the cross-channel fixture report.") {
      const answer = messages.find(row=>row.tool_call_id==="fixture-ask_human");
      if (answer) {
        assert.equal(JSON.parse(answer.content).answer,"Pacific edition.");
        reply.content="Verified Pacific fixture report.";
      } else {
        reply=tool("ask_human",{question:"Which edition should I use for the cross-channel fixture report?"});
      }
    } else if (latest === "Revise this exact cross-channel fixture report.") {
      assert(messages.some(row=>String(row.content).includes("saved_response") &&
        String(row.content).includes("Verified Pacific fixture report.")));
      reply.content="Revised the exact Pacific fixture report.";
    } else if (latest === "Submit the disposable fixture application.") {
      const result = name => messages.find(row => row.tool_call_id === `fixture-${name}`)?.content;
      if (!result("record_required_outcomes")) {
        reply = tool("record_required_outcomes", {outcomes:[
          {id:"submit",kind:"action",description:"Submit the disposable fixture application",verify:"A submission receipt"},
        ]});
      } else if (!result("read_file")) {
        reply = tool("read_file", {path:"missing-application-form.txt"});
      } else if (!result("report_blocker")) {
        reply = tool("report_blocker", {outcome_id:"submit",category:"missing_access",
          reason:"The fixture application form is unavailable.",references:["fixture-read_file"]});
      } else {
        reply.content = "The fixture application is still open and awaiting review.";
      }
    } else if (latest === "Continue the incomplete fixture application.") {
      assert(messages.some(row => row.role === "assistant" &&
        String(row.content).includes("The fixture application is still open")));
      reply.content = "Continued the same incomplete fixture application.";
    } else if (typeof latest==="string" && latest.startsWith("Investigate the user's task as a member")) {
      reply.content = "Specialist fixture findings.";
    } else if (latest === "&researchers Send a fixture research brief.") {
      assert(messages.some(row=>JSON.stringify(row.content).includes("Specialist fixture findings.")));
      if (messages.some(row=>row.role==="tool")) {
        reply.content = "## Consolidated fixture brief.\n\n- **Finding** from the [source](https://example.test/news).";
      } else {
        mainPrompts.push(latest);
        assert(messages.some(row=>JSON.stringify(row.content).includes("as HTML by default")));
        reply = tool("write_file",{path:"outputs/brief.html",format:"markdown-report",inline_email:true,content:"# Consolidated fixture brief.\n\n**Finding** and a [source](https://example.test/news)."});
      }
    } else if (latest === "Follow up on the fixture brief.") {
      mainPrompts.push(latest);
      assert(messages.some(row=>row.role==="assistant" && row.content?.startsWith("## Consolidated fixture brief.")));
      reply.content = "Follow-up in the same chat.";
    } else if (latest === "Send a later update about the same subject.") {
      reply.content="Later update for the same Gmail thread.";
    } else if (latest === "Explain the detail in the report I replied to.") {
      assert(messages.some(row=>row.role==="system" &&
        row.content?.includes("requests for more examples, and explanations directly in the email body")));
      const history=messages.find(row=>row.role==="assistant" && row.content?.startsWith("Earlier Gmail references supplied by Kageha."));
      assert(history,JSON.stringify(messages));
      const references=JSON.parse(history.content.slice(history.content.indexOf("\n")+1));
      assert.equal(references[0].relation,"direct reply");
      assert.equal(references[0].source,"confirmed HTML report attachment");
      assert.match(references[0].excerpt,/Scheduled news brief[^]*The main story/);
      assert(references.some(row=>row.relation==="same Gmail thread" &&
        row.excerpt==="Later update for the same Gmail thread."));
      reply.content="Answered from the report attachment.";
    } else if (latest === "Continue the briefing from a fresh conversation.") {
      const history=messages.find(row=>row.role==="assistant" && row.content?.includes("matching subject in an earlier thread"));
      assert(history?.content.includes("Scheduled news brief"),JSON.stringify(messages));
      reply.content="Reused the matching prior subject.";
    } else if (latest === "Explain this referenced report in a new conversation.") {
      const history=messages.find(row=>row.role==="assistant" && row.content?.startsWith("Earlier Gmail references supplied by Kageha."));
      assert(history,JSON.stringify(messages));
      const [reference]=JSON.parse(history.content.slice(history.content.indexOf("\n")+1));
      assert.equal(reference.relation,"direct reply");
      assert.match(reference.excerpt,/Scheduled news brief[^]*The main story/);
      reply.content="Recalled the explicitly referenced report.";
    } else if (latest === "Save Vermont maple as my fixture preference.") {
      if (messages.some(row=>row.role==="tool")) {
        assert.match(messages.filter(row=>row.role==="tool").at(-1).content,/Vermont maple/);
        reply.content="Saved the fixture preference.";
      } else {
        reply=tool("memory_put",{id:"mail-fixture-preference",body:"The owner prefers Vermont maple.",expected_revision:0});
      }
    } else if (latest === "What did I say to remember for the fixture?") {
      if (messages.some(row=>row.role==="tool")) {
        assert.match(messages.filter(row=>row.role==="tool").at(-1).content,/Vermont maple/);
        reply.content="Recalled the fixture mailbox preference.";
      } else {
        reply=tool("memory_get",{id:"mail-fixture-preference"});
      }
    } else if (latest === "Prepare bike maintenance advice for the fixture.") {
      reply.content="For pedal-powered transport, lubricate your bicycle chain and check the brakes.";
    } else if (latest === "What did you recommend for caring for my cycle?") {
      const history=messages.find(row=>row.role==="assistant" &&
        row.content?.includes("similar earlier conversation") && row.content?.includes("lubricate your bicycle chain"));
      assert(history,JSON.stringify(messages));
      reply.content="Recalled the bicycle advice by meaning.";
    } else if (latest === "Make a brief that needs one essential fixture detail.") {
      const result=messages.filter(row=>row.role==="tool").at(-1);
      if (!result) {
        assert(!tools.some(row=>["ask_human","browser_sign_in_handoff"].includes(row.function.name)));
        assert(messages.some(row=>JSON.stringify(row.content).includes("put a specific question")));
        reply=tool("ask_human",{question:"Which fixture edition should I use?"});
      } else {
        reply.content="The outline is ready. Which fixture edition should I use?";
      }
    } else if (latest === "Use the afternoon fixture edition.") {
      assert(messages.some(row=>row.role==="assistant" &&
        row.content?.includes("Which fixture edition should I use?")));
      reply.content="Here is the afternoon fixture edition.";
    } else if (["Send the test recipient the fixture update.","Send the test recipient an expired fixture draft."].includes(latest)) {
      const expiring=latest.includes("expired");
      const result=messages.filter(row=>row.role==="tool").at(-1);
      if (!result) {
        mainPrompts.push(latest);
        assert(tools.some(row=>row.function.name==="gmail_prepare_send"));
        reply = tool("gmail_prepare_send",{to:reader,subject:expiring?"Expiring fixture":"Exact fixture update",
          body:expiring?"Expired fixture body.":"Approved fixture body.",request_key:"third-party-fixture"});
      } else {
        assert.match(result.content,/pending_review/);
        reply.content = "The fixture draft needs your approval.";
      }
    } else if (typeof latest === "string" && latest.startsWith("Read the attached fixture file.")) {
      const result=messages.filter(row=>row.role==="tool").at(-1);
      if (!result) {
        mainPrompts.push(latest);
        const attachment=latest.match(/\x60(inputs\/[^\x60]+)\x60/)?.[1];
        assert(attachment,latest);
        reply=tool("read_file",{path:attachment});
      } else {
        assert.match(result.content,/Owner attachment text/);
        reply.content="The inbound attachment was read.";
      }
    } else if (["Email me the complete fixture study pack.","Email me the incomplete fixture study pack."].includes(latest)) {
      const edition = latest.includes("incomplete") ? "incomplete" : "complete";
      reply = messages.some(row=>row.role==="tool")
        ? {role:"assistant",content:"The study pack is queued."}
        : tool("scheduled_jobs",{op:"run_now",job:{name:"Fixture study pack",delivery:"email",
          instruction:"Produce the " + edition + " fixture study pack.",inline_report:true,required_pdfs:studyFiles}});
    } else if (["Produce the complete fixture study pack.","Produce the incomplete fixture study pack."].includes(latest)) {
      const writes = messages.filter(row=>row.role==="tool");
      for (const write of writes) assert.match(write.content,/artifact_path/);
      const count = latest.includes("incomplete") ? 1 : studyFiles.length;
      if (writes.length >= count) {
        reply.content = studySummary;
      } else {
        const name = studyFiles[writes.length];
        const content = name.startsWith("05-")
          ? "<!-- report-landscape -->\n\n# Q1. Request path\n\n" + studyDiagram("Request path") +
            "\n\n<!-- report-page-break -->\n\n## Q2. Data pipeline\n\n" + studyDiagram("Data pipeline")
          : "# Fixture " + name + "\n\nStudy pack content.";
        reply = tool("write_file",{path:"outputs/"+name,format:"markdown-report",content});
        reply.tool_calls[0].id += `-${writes.length}`;
      }
    } else if (latest === "Email me a daily fixture at 8 a.m. Vancouver time.") {
      reply = messages.some(row=>row.role==="tool")
        ? {role:"assistant",content:"The recurring fixture job is scheduled."}
        : tool("scheduled_jobs",{op:"create",job:{name:"Recurring thread report",
          instruction:"Produce today's recurring fixture report.",delivery:"email",
          timing:{cadence:"daily",timezone:"America/Vancouver",time:"08:00"}}});
    } else if (latest === "Produce today's recurring fixture report.") {
      reply.content="Verified recurring report.";
    } else if (latest === "Email me a one-time fixture report now.") {
      reply = messages.some(row=>row.role==="tool")
        ? {role:"assistant",content:"The one-time fixture job is queued."}
        : tool("scheduled_jobs",{op:"run_now",job:{name:"Thread fixture report",
          instruction:"Produce a fixture result for the original email thread.",delivery:"email",media_followup:videoReports}});
    } else if (latest === "Produce a fixture result for the original email thread.") {
      const earlier=messages.filter(row=>row.role==="tool");
      if (videoReports && !earlier.length) {
        assert(tools.some(row=>row.function.name==="queue_report_video"));
        const message=tool("queue_report_video",{title:"Packing the box",scenes:[
          {title:"At intake",caption:"Move to the sealing station.",movement:{from:"Intake",to:"Sealing"}},
          {title:"At sealing",caption:"The package is ready for a label."},
        ]});
        res.end(JSON.stringify({choices:[{message}]}));
        return;
      }
      if (videoReports) assert.equal(JSON.parse(earlier[0].content).status,"queued");
      const results=earlier.slice(Number(videoReports));
      const formats=pdfReports ? ["html","pdf"] : ["html"];
      results.slice(0,formats.length).forEach(row=>assert.match(row.content,/artifact_path/));
      if (results.length > formats.length) {
        assert.match(results.at(-1).content,/handled_by_backend/);
        reply.content="Internal diagnostics: I tried a separate Gmail draft because the Gmail tool could not attach files.";
      } else if (results.length === formats.length) {
        reply=tool("gmail_prepare_send",{to:owner,subject:"Redundant fixture draft",
          body:"This duplicate should not be queued.",request_key:"duplicate-fixture-email"});
      } else {
        assert(!tools.some(row=>["ask_human","browser_sign_in_handoff"].includes(row.function.name)));
        assert(messages.some(row=>JSON.stringify(row.content).includes("format=markdown-report")));
        const format=formats[results.length];
        reply=tool("write_file",{path:`outputs/scheduled-brief.${format}`,
          format:"markdown-report",content:"# Scheduled news brief\n\n## The main story\n\n**Finding** and [source](https://example.test/news)."});
        reply.tool_calls[0].id+=`-${format}`;
      }
    } else if (typeof latest === "string" && latest.startsWith("Make the iMessage fixture")) {
      assert(messages.some(row=>row.role==="system" && row.content.includes("automatically")));
      const previous = messages.some(row=>row.role==="tool");
      if (latest.includes("attachment") && !previous) {
        mainPrompts.push(latest);
        reply=tool("write_file",{path:"outputs/phone-fixture.txt",content:"Same turn attachment."});
      } else {
        if (!previous) mainPrompts.push(latest);
        reply.content=latest.includes("attachment") ? "Completed the iMessage attachment fixture." : "Private iMessage fixture result.";
      }
    } else if (typeof latest === "string" && latest.startsWith("Make the WhatsApp fixture")) {
      assert(messages.some(row=>row.role==="system" && row.content.includes("paired WhatsApp")));
      reply.content=latest.includes("unconfirmed") ? "Private WhatsApp unconfirmed fixture." : "Confirmed WhatsApp fixture.";
    } else if (latest === "Describe the quoted request fixture.") {
      reply.content = "Only new email text selects a destination.";
    } else if (typeof latest === "string" && latest.includes("Do not run this fixture")) {
      assert.fail("An unverified email reached the model");
    }
    res.end(JSON.stringify({choices:[{message:reply}]}));
  } catch (error) { raised=error; res.writeHead(500).end(); }
});

async function listen(server, protocol) {
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  return protocol + "://127.0.0.1:" + server.address().port;
}
async function until(check,label,timeout=42000) {
  for (const stop=Date.now()+timeout;Date.now()<stop;) {
    if (raised) throw raised;
    const value=await check();
    if (value) return value;
    await delay(125);
  }
  throw Error("Timed out waiting for "+label);
}
async function api(endpoint, body, {status=200,method=body===undefined?"GET":"POST",auth=token}={}) {
  const response=await fetch(base+endpoint,{method,headers:{Authorization:"Bearer "+auth,"Content-Type":"application/json"},
    body:body===undefined?undefined:JSON.stringify(body),signal:AbortSignal.timeout(12000)});
  const data=await response.json();
  assert.equal(response.status,status,JSON.stringify(data));
  return data;
}
async function start() {
  const offset=fs.existsSync(log)?fs.statSync(log).size:0;
  const fd=fs.openSync(log,"a",0o600);
  try {
    app=spawn(binary,["serve",path.join(root,"workspace"),path.join(root,"state"),"127.0.0.1:0"],
      {env,stdio:["ignore",fd,fd]});
  } finally {fs.closeSync(fd);}
  base=await until(()=>{
    const text=fs.readFileSync(log,"utf8").slice(offset);
    if (app.exitCode!==null) throw Error(text);
    const endpoint=text.match(/listening on (\S+)/)?.[1];
    return endpoint&&"http://"+endpoint;
  },"backend");
}
async function stop() {
  if (app?.exitCode===null && app.signalCode===null) {
    app.kill();
    await once(app,"exit");
  }
}
async function phone(route, data, secret = bridgeToken, expected = 200) {
  const res=await fetch(gatewayOrigin+route,{method:"POST",body:JSON.stringify(data),
    headers:{authorization:"Bearer "+secret,"content-type":"application/json"}});
  const result=await res.json();
  assert.equal(res.status,expected,JSON.stringify(result));
  return result;
}
function callback(flow, code, options) {
  const state=new URL(flow.authorization_url).searchParams.get("state");
  return api(gmail+"/callback?"+new URLSearchParams({state,code}),undefined,options);
}
function persisted(query,...values) {
  const db=new DatabaseSync(path.join(root,"state","native-chats.sqlite"),{readOnly:true});
  try {return db.prepare(query).get(...values);} finally {db.close();}
}
function replies(text) {
  return sends.filter(send=>send.to===owner && send.text.includes(text));
}
function decodedPart(mime, start) {
  const offset=mime.indexOf(start);
  assert.notEqual(offset,-1,`Missing MIME part ${start}`);
  const part=mime.slice(offset).split("\r\n\r\n",2)[1].split(/\r\n--/)[0];
  return Buffer.from(part,"base64");
}

async function verifyIncompleteReply() {
  const threadId = "incomplete-application-fixture";
  const command = incoming("Submit the disposable fixture application.", {threadId});
  const notice = await until(() => replies("The fixture application is still open")
    .find(row => row.parent === `<${command}@example.test>`), "incomplete application in the original Gmail thread");
  const original = persisted("SELECT chat,turn FROM ui_email_commands WHERE message=?", command);
  assert.equal((await api(`/api/sessions/${original.chat}/turns/${original.turn}`)).status, "unverified");
  assert.equal(notice.threadId, threadId);
  assert.match(notice.text, /^Kageha couldn’t verify completion\./);
  assert.match(notice.text, /Reply in this Gmail thread to continue the task\./);
  if (handoffOnly) {
    const link = new URL(notice.text.match(/https:\/\/\S+/)[0]);
    assert.equal(link.origin, "https://workspace.fixture.test");
    assert.equal(link.searchParams.get("session"), original.chat);
    assert.equal(link.searchParams.has("focus"), false);
  } else {
    assert.doesNotMatch(notice.text, /Open your private Kageha task:/);
  }
  const answer = incoming("Continue the incomplete fixture application.", {threadId,inReplyTo:notice.rfc});
  const continued = await until(() => replies("Continued the same incomplete fixture application.")
    .find(row => row.parent === `<${answer}@example.test>`), "continuation returns to the same Gmail thread");
  assert.equal(continued.threadId, threadId);
  assert.equal(persisted("SELECT chat FROM ui_email_commands WHERE message=?", answer).chat, original.chat);
}

async function verifyChannelHandoff(botOrigin) {
  const read = (session,turn) => api(`/api/sessions/${session}/handoff?turn=${turn}`);
  async function send(session,turn) {
    const found = (await read(session,turn)).destinations.find(row=>row.channel==="email");
    assert.equal(found.detail,"o•••@example.test");
    return api(`/api/sessions/${session}/handoff`,{channel:"email",binding:found.binding,target:{turn,kind:"result"}});
  }
  await api("/api/channels/telegram",{
    enabled:true,allowed_users:"123",bot_token:"cross-channel-fixture",base_url:botOrigin,
  },{method:"PUT"});
  telegramUpdates.push({update_id:1,message:{message_id:5,from:{id:123},chat:{id:123,type:"private"},
    text:"Prepare the cross-channel fixture report."}});
  const notice = await until(()=>telegramSends.find(row=>row.text.includes("focus=question")),"Telegram question handoff");
  const link = new URL(notice.text.match(/https:\/\/\S+/)[0]);
  const chat = link.searchParams.get("session");
  const turn = link.searchParams.get("turn");
  const question = link.searchParams.get("workItem");
  await api(`/api/sessions/${chat}/questions/${question}`,{answer:"Pacific edition."});
  await until(async()=> (await api(`/api/sessions/${chat}/turns/${turn}`)).status==="completed","Telegram-originated result");
  loseHandoffReceipt = true;
  const [first, second] = await Promise.all([send(chat,turn),send(chat,turn)]);
  const id = first.handoffs[0].id;
  assert.equal(second.handoffs[0].id,id);
  const mailed = await until(()=>sends.find(row=>row.rfc===`<${id}@kageha.local>`),"Gmail private result link");
  assert.equal(mailed.to,owner);
  assert(mailed.text.includes(turn) && mailed.text.includes("focus=result"));
  assert(!mailed.text.includes("Verified Pacific fixture report."),"The explicit email handoff exposed the report content");
  const receipt = await until(async()=> (await read(chat,turn)).handoffs.find(row=>row.id===id && row.state==="sent"),"Sent proof after lost provider HTTP response");
  assert.equal(receipt.state,"sent");
  const forwarded = incoming("Revise this exact cross-channel fixture report.",{threadId:"forwarded-other-thread",inReplyTo:mailed.rfc});
  const reply = incoming("Revise this exact cross-channel fixture report.",{threadId:mailed.threadId,inReplyTo:mailed.rfc});
  events.push(reply);
  await until(()=>persisted("SELECT state FROM ui_email_commands WHERE message=?",forwarded)?.state==="done","forwarded quote discarded");
  const revision = await until(()=>persisted("SELECT answer FROM native_chat_turns WHERE chat_id=? AND request_id LIKE 'handoff-reply-%' AND status='completed'",chat),"same Telegram task revised through Gmail");
  assert.match(revision.answer,/Revised the exact Pacific fixture report/);
  const automaticResult = await until(()=>sends.find(row=>row.text.includes("The result is ready in Kageha.")),"revision returned to the same Gmail conversation");
  assert.equal(automaticResult.threadId,mailed.threadId);
  const returnedLink = new URL(automaticResult.text.match(/https:\/\/\S+/)[0]);
  assert.equal(returnedLink.searchParams.get("session"),chat);
  assert.notEqual(returnedLink.searchParams.get("turn"),turn);
  assert.equal((await api(`/api/sessions/${chat}/turns/${returnedLink.searchParams.get("turn")}`)).response,revision.answer);
  assert.equal(sends.filter(row=>row.rfc===mailed.rfc).length,1);
  assert.equal(persisted("SELECT COUNT(*) AS n FROM ui_channel_handoff_replies WHERE handoff=? AND state='applied'",id).n,1);

  const emailThread = "channel-handoff-original-gmail";
  const ownCommand = incoming("Start a separate paired email fixture.",{threadId:emailThread});
  const originOutput = await until(()=>sends.find(row=>row.parent===`<${ownCommand}@example.test>`),"original Gmail result");
  assert.equal(originOutput.threadId,emailThread);
  const focus = new URL(originOutput.text.match(/https:\/\/\S+/)[0]);
  const emailChat = focus.searchParams.get("session"), emailTurn = focus.searchParams.get("turn");
  assert(emailChat && emailTurn);
  const sameThreadHandoff = await send(emailChat,emailTurn);
  const sameThread = await until(()=>sends.find(row=>row.rfc===`<${sameThreadHandoff.handoffs[0].id}@kageha.local>`),"same-thread Gmail handoff");
  assert.equal(sameThread.threadId,emailThread);
  assert.notEqual(sameThread.providerRfc,sameThread.rfc);
  const rewrittenReply = incoming("Continue the original Gmail fixture.",{
    threadId:emailThread,inReplyTo:sameThread.providerRfc,
  });
  await until(()=>persisted(`SELECT r.state FROM ui_channel_handoff_replies r
    JOIN ui_channel_handoffs h ON r.handoff=h.id WHERE h.id=?`,sameThreadHandoff.handoffs[0].id)?.state==="applied",
    "the Gmail-rewritten reply resumes the exact handoff");
  assert.equal(persisted("SELECT turn FROM ui_email_commands WHERE message=?",rewrittenReply).turn,null);
  const rewrittenResult = await until(()=>sends.find(row=>row.threadId===emailThread
    && row.parent===sameThread.providerRfc && row.text.includes("The result is ready in Kageha.")),
    "a result using the Gmail-assigned parent and original thread");
  assert.equal(new URL(rewrittenResult.text.match(/https:\/\/\S+/)[0]).searchParams.get("session"),emailChat);
  const follow = await api("/api/chat/stream",{session_id:emailChat,client_request_id:"web-revise-email-fixture",
    message:"Revise the Gmail-initiated fixture.",revision_source_turn_id:emailTurn,event_stream:"session"});
  await until(async()=> (await api(`/api/sessions/${emailChat}/turns/${follow.turn_id}`)).status==="completed",
    "a Web UI revision in the Gmail task");
  const subsequent = await send(emailChat,follow.turn_id);
  const returned = await until(()=>sends.find(row=>row.rfc===`<${subsequent.handoffs[0].id}@kageha.local>`),
    "a Web UI revision delivered to the original Gmail thread");
  assert.equal(returned.threadId,emailThread);
  console.log("Verified Telegram → workspace question → Gmail exact result, same-thread replies, forwarded quote rejection, Gmail Sent reconciliation, and duplicate suppression.");
}

try {
  fs.mkdirSync(path.join(root,"workspace"));
  const key=path.join(root,"key.pem"),cert=path.join(root,"cert.pem");
  execFileSync("openssl",["req","-x509","-newkey","rsa:2048","-nodes","-days","1","-subj","/CN=localhost",
    "-addext","subjectAltName=DNS:localhost,IP:127.0.0.1","-addext","basicConstraints=critical,CA:FALSE",
    "-keyout",key,"-out",cert],{stdio:"ignore"});
  provider=https.createServer({key:fs.readFileSync(key),cert:fs.readFileSync(cert)},async (req,res)=>{
    try {
      const url=new URL(req.url,"https://localhost");
      const scope="https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/gmail.send openid";
      let result;
      if (handoffOnly && url.pathname.startsWith("/botcross-channel-fixture/")) {
        const data = JSON.parse(await collect(req));
        if (url.pathname.endsWith("/getUpdates")) {
          result={ok:true,result:telegramUpdates.filter(value=>value.update_id>=data.offset)};
        } else if (url.pathname.endsWith("/sendMessage")) {
          const sent = {message_id:1000+telegramSends.length,chat:{id:Number(data.chat_id),type:"private"},text:data.text};
          telegramSends.push(sent);
          result={ok:true,result:sent};
        } else { result={ok:true,result:{id:9000,is_bot:true}}; }
      } else if (url.pathname==="/token") {
        const code=new URLSearchParams(await collect(req)).get("code");
        assert(["owner-grant","owner-reconnect","mailbox-grant","mailbox-regrant","mailbox-reconnect","mailbox-impostor"].includes(code));
        result={access_token:code,refresh_token:"refresh-"+code,expires_in:3600,scope};
      } else {
        const grant=req.headers.authorization?.replace(/^Bearer /,"");
        const isOwner=grant==="owner-grant" || grant==="owner-reconnect";
        assert(isOwner || /^mailbox-(grant|regrant|reconnect|impostor)$/.test(grant));
        const email=isOwner?owner:mailbox;
        const sub=isOwner?"fixture-google-owner":grant==="mailbox-impostor"?"fixture-other-google-user":"fixture-google-mailbox";
        if (url.pathname==="/identity") result={sub,email,email_verified:true};
        else if (url.pathname==="/profile") result={emailAddress:email,historyId:String(events.length+1)};
        else if (url.pathname==="/history") {
          assert(!isOwner);
          if (expireHistory) {expireHistory=false;res.writeHead(404).end("{}");return;}
          const start=Number(url.searchParams.get("startHistoryId"))-1;
          result={historyId:String(events.length+1),history:events.slice(start).map(id=>({messagesAdded:[{message:{id}}]}))};
        } else if (url.pathname==="/messages") {
          const search=url.searchParams.get("q");
          if (url.searchParams.has("labelIds") && url.searchParams.get("labelIds")==="INBOX") {
            result={messages:[...inbox.keys()].map(id=>({id}))};
          } else {
            assert.equal(url.searchParams.get("labelIds"),"SENT");
            const match=search?.slice("rfc822msgid:".length);
            const rows=isOwner?sent:delivered;
            result={messages:[...rows.values()].filter(row=>row.payload.headers.some(h=>h.name==="Message-ID"&&h.value===match))
              .map(row=>({id:row.id,threadId:row.threadId}))};
          }
        } else if (url.pathname==="/messages/send") {
          const data=JSON.parse(await collect(req));
          const mime=Buffer.from(data.raw,"base64url").toString();
          const [headers,body] = mime.split(/\r\n\r\n(?=[\s\S])/);
          const readHeader=name=>headers.match(new RegExp("^"+name+": ([^\\r\\n]+)","m"))?.[1];
          const firstPart=mime.match(/Content-Transfer-Encoding: base64\r\n\r\n([A-Za-z0-9+/=\r\n]+)/);
          const id="gmail-delivered-"+(sends.length+1);
          const threadId=data.threadId||"provider-new-thread-"+id;
          const rfc=mime.includes('filename="scheduled-brief.html"')
            ? `<${id}@mail.gmail.com>` : readHeader("Message-ID");
          const providerRfc = handoffOnly && data.threadId==="channel-handoff-original-gmail"
            && rfc?.startsWith("<kageha-handoff-") ? `<${id}@mail.gmail.com>` : rfc;
          const entry={id,threadId,grant,to:readHeader("To"),from:readHeader("From"),parent:readHeader("In-Reply-To"),
            rfc,providerRfc,text:Buffer.from(firstPart?.[1]??body??"","base64").toString(),mime};
          assert.equal(entry.from,email);
          sends.push(entry);
          delivered.set(id,{id,threadId,labelIds:["SENT"],payload:{headers:[{name:"Message-ID",value:entry.providerRfc}]}});
          if (loseHandoffReceipt && entry.rfc?.startsWith("<kageha-handoff-")) {
            loseHandoffReceipt=false;
            req.socket.destroy();
            return;
          }
          result={id,threadId};
        } else {
          const id=url.pathname.match(/^\/messages\/([^/]+)$/)?.[1];
          assert(id,url.pathname);
          result=(isOwner?sent:inbox).get(id) || delivered.get(id);
          if (!result) {res.writeHead(404).end("{}");return;}
        }
      }
      res.writeHead(200,{"content-type":"application/json"}).end(JSON.stringify(result));
    } catch (error) {raised=error;res.writeHead(500).end("{}");}
  });
  const gmailBase=await listen(provider,"https"), modelBase=await listen(model,"http");
  personalDb=journal(path.join(root,"personal.sqlite"));
  const homeApi=(...args)=>backend(base,token)(...args);
  homeApi.file=(...args)=>backend(base,token).file(...args);
  gateway=createService({toolToken,bridgeToken,macOwner:"+16045550101"},personalDb,{api:homeApi});
  gatewayOrigin=await listen(gateway,"http");
  const videoEnvironment = {};
  if (videoReports) {
    const ffmpeg=execFileSync("which",["ffmpeg"],{encoding:"utf8"}).trim();
    const quote=value=>"'"+value.replaceAll("'","'\\''")+"'";
    const wrapper=path.join(root,"ffmpeg");
    fs.writeFileSync(wrapper,"#!/bin/sh\nwhile [ ! -f "+quote(videoGate)+" ]; do [ -d "+quote(root)+
      " ] || exit 1; /bin/sleep 1; done\nexec "+quote(ffmpeg)+' "$@"\n',{mode:0o700});
    videoEnvironment.KAGEHA_REPORT_FFMPEG=wrapper;
  }
  env={...credentialFixture(root),...videoEnvironment,KAGEHA_SERVER_TOKEN:token,KAGEHA_LEGACY_SESSIONS_DIR:path.join(root,"empty"),
    KAGEHA_PERSONAL_GATEWAY:gatewayOrigin,KAGEHA_PERSONAL_TOKEN:toolToken,
    ...(handoffOnly && {KAGEHA_HANDOFF_ORIGIN:"https://workspace.fixture.test/"}),
    KAGEHA_PROVIDER_URL:modelBase+"/v1/chat/completions",KAGEHA_MODEL:"fixture",
    KAGEHA_CA_BUNDLE:cert,KAGEHA_OAUTH_GMAIL_AUTHORIZE_URL:gmailBase+"/authorize",
    KAGEHA_OAUTH_GMAIL_TOKEN_URL:gmailBase+"/token",KAGEHA_OAUTH_GMAIL_PROFILE_URL:gmailBase+"/profile",
    KAGEHA_OAUTH_GMAIL_API_URL:gmailBase,KAGEHA_GMAIL_IDENTITY_URL:gmailBase+"/identity",
    ...(semanticMail ? {
      KAGEHA_EMAIL_SEMANTIC_MEMORY:"1",
      KAGEHA_EMAIL_EMBEDDING_MODEL:process.env.KAGEHA_EMAIL_EMBEDDING_MODEL,
      KAGEHA_EMAIL_EMBEDDING_BASE_URL:process.env.KAGEHA_EMAIL_EMBEDDING_BASE_URL,
      KAGEHA_EMAIL_EMBEDDING_DIMENSIONS:process.env.KAGEHA_EMAIL_EMBEDDING_DIMENSIONS,
    } : {}),
  };
  await start();
  await api(route,undefined,{auth:"wrong",status:401});
  assert.equal((await api(route)).state,"unconfigured");
  await api(gmail+"/setup",{client_id:"fixture-client",redirect_uri:base+gmail+"/callback"},{method:"PUT"});
  await callback(await api(gmail+"/connect",{}),"owner-grant");
  const secondary=await api(gmail+"/accounts",{});
  account=secondary.account;
  const secondaryPath=gmail+"/accounts/"+account;
  await callback(secondary,"mailbox-grant");
  await callback(await api(secondaryPath+"/connect",{enable_send:true}),"mailbox-regrant");
  await api(secondaryPath+"/access",{agents:["main"],write_agents:["main"]},{method:"PUT"});
  await api(route,{op:"configure",owner:"gmail",mailbox:"gmail"},{status:400});
  assert.equal((await api(route,{op:"configure",owner:"gmail",mailbox:account})).state,"paused");
  assert.equal((await api(route,{op:"enable"})).state,"enabled");
  assert.equal((await api(route)).mailbox_email,mailbox);
  if (handoffOnly) {
    await verifyChannelHandoff(gmailBase);
    await verifyIncompleteReply();
  } else await verifyExistingEmail(secondaryPath,homeApi);
} catch (error) {
  if (fs.existsSync(log)) console.error(fs.readFileSync(log,"utf8").slice(-6000));
  throw error;
} finally {
  await stop();
  for (const server of [gateway,provider,model]) if (server?.listening) {
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
  }
  personalDb?.close();
  fs.rmSync(root,{recursive:true,force:true});
}

async function verifyExistingEmail(secondaryPath,homeApi) {
  await api("/api/agents",{id:"research",name:"Research agent",system_prompt:"Find independent fixture details."});
  await api("/api/teams",{id:"researchers",name:"Researchers",mode:"parallel",agents:["research"]});

  const first = incoming("&researchers Send a fixture research brief.");
  const firstReply=await until(()=>replies("Consolidated fixture brief.")[0],"same-thread team brief");
  assert.equal(firstReply.threadId,thread);
  assert.equal(firstReply.parent,`<${first}@example.test>`);
  assert.match(firstReply.mime,/Content-Type: multipart\/mixed[^]*Content-Type: multipart\/alternative/);
  assert.match(decodedPart(firstReply.mime,"Content-Type: text/html; charset=utf-8").toString(),/<h1>Consolidated fixture brief\.<\/h1>[^]*<strong>Finding<\/strong>[^]*href="https:\/\/example\.test\/news"/);
  assert.match(decodedPart(firstReply.mime,'filename="brief.html"').toString(),/<h1>Consolidated fixture brief\.<\/h1>[^]*<strong>Finding<\/strong>/);
  assert.equal(firstReply.from,mailbox);
  events.push(first);
  const duplicate = "duplicated-delivery";
  inbox.set(duplicate,{...inbox.get(first),id:duplicate});
  events.push(duplicate);
  const forged=incoming("Do not run this fixture.",{different:"This is not the incoming text."});
  const altered=incoming("Do not run this fixture.",{file:"bad attachment",originalFile:"new attachment"});
  const forgedHtml=incoming("<div>Do not run this fixture.</div>",{
    html:true,different:"<div>This does not match the incoming HTML.</div>",
  });
  const follow=incoming(
    '<div>Follow up on the <b>fixture brief</b>.</div><div>On Nov 28, Kageha wrote:</div>' +
    '<blockquote type="cite">Do not run this fixture.</blockquote>',
    {html:true,inReplyTo:firstReply.rfc,subject:"Re: Fixture mail command"});
  const legacy=new DatabaseSync(path.join(root,"state","native-chats.sqlite"));
  try {
    legacy.exec("PRAGMA busy_timeout=3000");
    assert.equal(legacy.prepare(`INSERT INTO ui_email_commands(pair,message,queued,state,reason)
      SELECT pair,?,?,'held','Gmail message needs a plain text command'
      FROM ui_email_commands WHERE message=?`).run(follow,Date.now()/1000,first).changes,1);
  } finally {legacy.close();}
  await api(route,{op:"retry",message_id:follow});
  const followReply=await until(()=>replies("Follow-up in the same chat.")
    .find(item=>item.parent===`<${follow}@example.test>`),"recovered rich-text follow-up");
  assert.equal(followReply.threadId,thread);
  await api(route,{op:"retry",message_id:follow},{status:409});
  const copiedTo=`"Owner, Verified" <${owner}>, Kageha <${mailbox}>`;
  const copied="owner-copied-reply";
  const held=new DatabaseSync(path.join(root,"state","native-chats.sqlite"));
  try {
    held.exec("PRAGMA busy_timeout=3000");
    assert.equal(held.prepare(`INSERT INTO ui_email_commands(pair,message,queued,state,reason)
      SELECT pair,?,?,'held','Invalid recipient' FROM ui_email_commands WHERE message=?`)
      .run(copied,Date.now()/1000,first).changes,1);
  } finally {held.close();}
  incoming("Follow up on the fixture brief.",{
    id:copied,to:copiedTo,originalTo:`${mailbox}, ${owner}`,inReplyTo:firstReply.rfc,
    subject:"Re: Fixture mail command"});
  await api(route,{op:"retry",message_id:copied});
  const copiedReply=await until(()=>replies("Follow-up in the same chat.")
    .find(item=>item.parent===`<${copied}@example.test>`),"recovered owner-copied reply");
  assert.equal(copiedReply.threadId,thread);
  assert.equal(copiedReply.to,owner);
  const extraRecipient=incoming("Do not run this fixture.",{
    to:`${mailbox}, ${reader}`,inReplyTo:firstReply.rfc});
  const noParent=incoming("Do not run this fixture.",{to:copiedTo});
  const mismatchedRecipients=incoming("Do not run this fixture.",{
    to:copiedTo,originalTo:mailbox,inReplyTo:firstReply.rfc});
  for (const id of [duplicate,forged,altered,forgedHtml,extraRecipient,noParent,mismatchedRecipients]) {
    await until(()=>persisted("SELECT state FROM ui_email_commands WHERE message=?",id)?.state==="held","rejected "+id);
  }
  await api(route,{op:"retry",message_id:forgedHtml},{status:409});
  assert.equal(persisted("SELECT COUNT(*) n FROM ui_email_threads").n,1);
  assert.equal(replies("Consolidated fixture brief.").length,1);

  const screenshot = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jR1sAAAAASUVORK5CYII=","base64");
  const recovered = pastedScreenshot("held-image","Use the screenshot from this email.",screenshot);
  const heldImage = new DatabaseSync(path.join(root,"state","native-chats.sqlite"));
  try {
    heldImage.exec("PRAGMA busy_timeout=3000");
    assert.equal(heldImage.prepare(`INSERT INTO ui_email_commands(pair,message,queued,state,reason)
      SELECT pair,?,?,'held','The incoming Gmail message does not match the owner’s Sent copy.'
      FROM ui_email_commands WHERE message=?`).run(recovered,Date.now()/1000,first).changes,1);
  } finally {heldImage.close();}
  await api(route,{op:"retry",message_id:recovered});
  await until(()=>replies("Fixture result.").find(row=>row.parent===`<${recovered}@example.test>`),
    "the original email and pasted screenshot to run");
  const shot = persisted("SELECT chat,request FROM ui_email_commands WHERE message=?",recovered);
  const attach = persisted("SELECT paths FROM ui_turn_uploads WHERE chat_id=? AND request_id=?",shot.chat,shot.request);
  assert.equal(JSON.parse(attach.paths).length,1);
  assert.match(JSON.parse(attach.paths)[0],/screenshot\.png$/);
  await api(route,{op:"retry",message_id:recovered},{status:409});

  const differentScreenshot = Buffer.from(screenshot);
  differentScreenshot[differentScreenshot.length-1] ^= 1;
  const changedImage = pastedScreenshot("changed-image","Use this screenshot.",screenshot,differentScreenshot);
  const repeat = "changed-image-duplicate";
  inbox.set(repeat,{...inbox.get(changedImage),id:repeat});
  events.push(recovered,repeat);
  const notices = () => replies("Kageha put this email command on hold");
  const imageNotice = await until(()=>notices().find(row=>row.parent===`<${changedImage}@example.test>`),
    "an owner notice for changed screenshot bytes");
  assert.equal(imageNotice.threadId,thread);
  assert.match(imageNotice.text,/attachment does not match/);
  await until(()=>persisted("SELECT state FROM ui_email_commands WHERE message=?",repeat)?.state==="held",
    "a second copy of the held email");
  assert.equal(notices().filter(row=>row.parent===`<${changedImage}@example.test>`).length,1);
  assert.equal(notices().filter(row=>row.parent===`<${forged}@example.test>`).length,1);
  assert.equal(notices().filter(row=>row.parent===`<${mismatchedRecipients}@example.test>`).length,0);
  assert.equal(persisted("SELECT COUNT(*) n FROM native_chat_turns WHERE chat_id=? AND request_id=?",shot.chat,shot.request).n,1);
  assert.equal(persisted("SELECT turn FROM ui_email_commands WHERE message=?",changedImage).turn,null);
  const visibleHold = (await api(route)).recent_holds.find(row=>row.id===changedImage);
  assert.match(visibleHold.reason,/attachment does not match/);

  await phone("/internal/gmail-delivery",{op:"binding"},bridgeToken,403);
  const requestText="Make the iMessage fixture with an attachment, then send me the result on iMessage.";
  const phoneMail=incoming(requestText,{subject:"iMessage fixture",threadId:"imessage-fixture-thread"});
  const phoneRows=await until(async()=>{
    const {messages}=await phone("/bridge/poll",{});
    return messages.some(row=>row.attachment) && messages.some(row=>row.text.includes("Completed the iMessage attachment fixture.")) && messages;
  },"one Gmail run in the iMessage outbox");
  const original=persisted("SELECT chat,request,turn FROM ui_email_commands WHERE message=?",phoneMail);
  assert.equal(personalDb.prepare("SELECT COUNT(*) n FROM tasks").get().n,0);
  assert.equal(persisted("SELECT COUNT(*) n FROM native_chat_turns WHERE chat_id=?",original.chat).n,1);
  assert.equal(phoneRows.length,2);
  const download=await fetch(gatewayOrigin+"/bridge/attachment",{method:"POST",
    headers:{authorization:"Bearer "+bridgeToken},body:JSON.stringify({id:phoneRows.find(row=>row.attachment).id})});
  assert.equal(download.status,200);
  assert.match(await download.text(),/Same turn attachment/);
  events.push(phoneMail);
  await stop();
  await start();
  assert.deepEqual((await phone("/bridge/poll",{})).messages,phoneRows);
  for (const row of phoneRows) await phone("/bridge/receipt",{id:row.id,state:"sent",kind:"message"});
  await until(()=>persisted("SELECT state FROM ui_email_personal_delivery WHERE turn=?",original.turn)?.state==="sent","same-task send receipt");
  const originalTask=await api("/api/sessions/"+original.chat);
  assert.equal(originalTask.turns.find(turn=>turn.turn_id===original.turn).imessage_delivery,"sent");
  assert.equal(originalTask.messages.find(row=>row.role==="assistant" && row.turn_id===original.turn).imessage_delivery,"sent");
  assert.equal(mainPrompts.filter(text=>text===requestText).length,1);
  assert(!sends.some(row=>row.parent===`<${phoneMail}@example.test>`));

  const uncertain=incoming("Make the iMessage fixture, and deliver the result through iMessage.",{
    subject:"Uncertain iMessage fixture",threadId:"imessage-uncertain-thread"});
  const unconfirmed=await until(async()=> (await phone("/bridge/poll",{})).messages[0], "second iMessage result");
  await phone("/bridge/receipt",{id:unconfirmed.id,state:"uncertain",kind:"message"});
  const phoneNotice=await until(()=>replies("couldn’t confirm the iMessage send").find(row=>row.parent===`<${uncertain}@example.test>`),"Gmail notice for uncertain iMessage delivery");
  assert.equal(phoneNotice.threadId,"imessage-uncertain-thread");
  assert.match(phoneNotice.text,/Email · Uncertain iMessage fixture/);
  assert.doesNotMatch(phoneNotice.text,/Private iMessage fixture result/);
  assert.equal((await phone("/bridge/poll",{})).messages.length,0);

  const quoted=incoming("Describe the quoted request fixture.\n\n> Please send me the result on iMessage.",{
    subject:"Quoted destination fixture",threadId:"imessage-quoted-thread"});
  await until(()=>replies("Only new email text selects a destination.").some(row=>row.parent===`<${quoted}@example.test>`),"quoted direction stays in Gmail");
  assert.equal(personalDb.prepare("SELECT COUNT(*) n FROM personal_gmail_deliveries").get().n,2);

  const rebound=incoming("Make the iMessage fixture. Reply on iMessage.",{
    subject:"Paired destination fixture",threadId:"imessage-rebound-thread"});
  const queued=await until(async()=> (await phone("/bridge/poll",{})).messages[0], "delivery queued for original pairing");
  const port=Number(new URL(gatewayOrigin).port);
  gateway.closeAllConnections();
  await new Promise(resolve=>gateway.close(resolve));
  const pairedConfig={toolToken,bridgeToken,macOwner:"+16045550102",whatsappSelfChat:true};
  gateway=createService(pairedConfig,personalDb,{api:homeApi});
  gateway.listen(port,"127.0.0.1");
  await once(gateway,"listening");
  assert.equal(personalDb.prepare("SELECT state FROM outbox WHERE id=?").get(queued.id).state,"cancelled");
  assert.equal((await phone("/bridge/poll",{})).messages.length,0);
  await until(()=>replies("paired iMessage destination changed").some(row=>row.parent===`<${rebound}@example.test>`),"Gmail notice after pairing changes");

  const waEvents = new EventEmitter();
  const waOwner = "15550102030@s.whatsapp.net";
  const waRelays = [], acknowledgements = new Map();
  const whatsapp = {
    ev: waEvents, user: {id:waOwner}, end() {}, async sendPresenceUpdate() {},
    waitForMessage(id) { return new Promise(resolve=>acknowledgements.set(id,resolve)); },
    async relayMessage(jid,message,{messageId}) {
      assert.equal(jid,waOwner);
      const text=message.extendedTextMessage?.text ?? message.conversation;
      waRelays.push({messageId,text});
      const acknowledge=acknowledgements.get(messageId);
      assert(acknowledge,"Wait for the exact WhatsApp acknowledgement before relaying");
      acknowledgements.delete(messageId);
      acknowledge(text.includes("unconfirmed") ? undefined : {tag:"ack",attrs:{id:messageId,class:"message"}});
    },
  };
  gateway.once("close",linkedWhatsApp(personalDb,path.join(root,"whatsapp-device"),()=>assert.fail("Unexpected WhatsApp input"),()=>{
    setImmediate(()=>waEvents.emit("connection.update",{connection:"open"}));
    return whatsapp;
  },(id,owner)=>canSendGmailWhatsApp(personalDb,pairedConfig,id,owner)));
  await until(()=>personalDb.prepare("SELECT value FROM meta WHERE id='whatsapp-link'").get()?.value==="connected","linked WhatsApp fixture");
  const waMail=incoming("Make the WhatsApp fixture. Send me the result on WhatsApp.",{threadId:"whatsapp-fixture-thread"});
  const waDone=await until(()=>persisted(`SELECT e.chat,e.turn,d.state FROM ui_email_commands e JOIN ui_email_personal_delivery d USING(turn)
    WHERE e.message=? AND d.state='sent'`,waMail),"WhatsApp receipt on the Gmail task");
  assert.deepEqual((await api("/api/sessions/"+waDone.chat)).turns[0].personal_delivery,{channel:"whatsapp",state:"sent"});
  assert.equal(waRelays.length,1);
  assert.match(waRelays[0].text,/Confirmed WhatsApp fixture/);
  assert(!sends.some(row=>row.parent===`<${waMail}@example.test>`));

  const waUnconfirmed = incoming("Make the WhatsApp fixture unconfirmed. Reply on WhatsApp.",{threadId:"whatsapp-unconfirmed-thread"});
  const waNotice=await until(()=>replies("couldn’t confirm the WhatsApp send").find(row=>row.parent===`<${waUnconfirmed}@example.test>`),"one Gmail notice after a lost WhatsApp acknowledgement");
  assert.equal(waNotice.threadId,"whatsapp-unconfirmed-thread");
  assert.doesNotMatch(waNotice.text,/Private WhatsApp unconfirmed fixture/);
  const waOriginal=persisted("SELECT chat,turn FROM ui_email_commands WHERE message=?",waUnconfirmed);
  const waTask=await api("/api/sessions/"+waOriginal.chat);
  assert.equal(waTask.turns.length,1);
  assert.deepEqual(waTask.turns[0].personal_delivery,{channel:"whatsapp",state:"uncertain"});
  assert.match(waTask.messages.find(message=>message.role==="assistant").text,/Private WhatsApp unconfirmed fixture/);
  assert.equal(personalDb.prepare("SELECT COUNT(*) n FROM tasks").get().n,0);
  assert.equal(waRelays.length,2);

  incoming("Read the attached fixture file.",{file:"Owner attachment text",subject:"New attachment",threadId:"attachment-thread"});
  await until(()=>replies("The inbound attachment was read.").length,"inbound attachment");

  const scheduleMessage=incoming("Email me a one-time fixture report now.",{threadId:"scheduled-reply-thread"});
  const scheduleReply=await until(()=>replies("Your report is ready.")[0],"scheduled result in the original Gmail thread");
  assert.match(scheduleReply.rfc,/@mail\.gmail\.com>$/);
  assert.equal(scheduleReply.threadId,"scheduled-reply-thread");
  assert.equal(scheduleReply.parent,`<${scheduleMessage}@example.test>`);
  assert.equal(scheduleReply.from,mailbox);
  assert.doesNotMatch(scheduleReply.text,/Internal diagnostics|Gmail tool/);
  assert(!((await api(secondaryPath+"/outbox")).messages.some(row=>row.message.subject==="Redundant fixture draft")));
  assert.match(decodedPart(scheduleReply.mime,'filename="scheduled-brief.html"').toString(),/<h1>Scheduled news brief<\/h1>/);
  if (pdfReports) {
    assert.match(scheduleReply.text,/attached HTML and PDF/);
    assert.match(scheduleReply.mime,/Content-Type: application\/pdf/);
    assert.equal(decodedPart(scheduleReply.mime,'filename="scheduled-brief.pdf"').subarray(0,5).toString(),"%PDF-");
  }
  if (videoReports) {
    assert.doesNotMatch(scheduleReply.mime,/video\/mp4/);
    fs.writeFileSync(videoGate,"");
    const video=await until(()=>sends.find(row=>row.mime.includes('filename="brief-explainer.mp4"')),
      "a clip in the original paired Gmail thread");
    assert.equal(video.parent,scheduleReply.rfc);
    assert.equal(video.threadId,scheduleReply.threadId);
    assert.equal(video.to,owner);
    assert.equal(video.from,mailbox);
    assert.equal(decodedPart(video.mime,'filename="brief-explainer.mp4"').subarray(4,8).toString(),"ftyp");
  }
  if (pdfReports) {
    const completeThread = "complete-study-pack-thread";
    const studyMessage = incoming("Email me the complete fixture study pack.",{
      threadId:completeThread, subject:"Complete study pack fixture",
    });
    const studyReply = await until(() => sends.find(row => row.threadId === completeThread &&
      row.mime.includes('filename="05-architecture-diagrams.pdf"')), "the complete five-PDF study pack");
    assert.equal(studyReply.parent,`<${studyMessage}@example.test>`);
    assert.match(studyReply.text,/Practice tracing a customer request/);
    assert.doesNotMatch(studyReply.text,/Your report is ready/);
    assert.match(decodedPart(studyReply.mime,"Content-Type: text/html; charset=utf-8").toString(),/<h1>Fixture study pack<\/h1>/);
    assert.deepEqual([...studyReply.mime.matchAll(/filename="([^"]+)"/g)].map(match=>match[1]),studyFiles);
    for (const filename of studyFiles) {
      assert.equal(decodedPart(studyReply.mime,`filename="${filename}"`).subarray(0,5).toString(),"%PDF-");
    }

    const incompleteThread = "incomplete-study-pack-thread";
    incoming("Email me the incomplete fixture study pack.",{
      threadId:incompleteThread, subject:"Incomplete study pack fixture",
    });
    const studyNotice = await until(() => replies("Fixture study pack is incomplete.")
      .find(row => row.threadId === incompleteThread), "a clear notice for an incomplete study pack");
    assert.match(studyNotice.text,/05-architecture-diagrams\.pdf/);
    assert.doesNotMatch(studyNotice.mime,/filename=/);
  }
  const later=incoming("Send a later update about the same subject.",{
    threadId:"scheduled-reply-thread",inReplyTo:scheduleReply.rfc,subject:"Re: Fixture mail command"});
  await until(()=>replies("Later update for the same Gmail thread.")
    .find(row=>row.parent===`<${later}@example.test>`),"a newer message in the report thread");
  const reportFollow=incoming("Explain the detail in the report I replied to.",{
    threadId:"scheduled-reply-thread",inReplyTo:scheduleReply.rfc,subject:"Re: Fixture mail command"});
  const bySubject=incoming("Continue the briefing from a fresh conversation.",{
    threadId:"matching-subject-thread",subject:"Fixture mail command"});
  const newThreadReference=incoming("Explain this referenced report in a new conversation.",{
    threadId:"new-report-reference-thread",subject:"A new subject",inReplyTo:scheduleReply.rfc});
  const remember=incoming("Save Vermont maple as my fixture preference.",{
    threadId:"mail-note-write-thread",subject:"Fixture preference"});
  const bicycle=semanticMail && incoming("Prepare bike maintenance advice for the fixture.",{
    threadId:"bicycle-advice-thread",subject:"Maintenance"});
  await Promise.all([
    until(()=>replies("Answered from the report attachment.").find(row=>row.parent===`<${reportFollow}@example.test>`),"direct report attachment recall"),
    until(()=>replies("Reused the matching prior subject.").find(row=>row.parent===`<${bySubject}@example.test>`),"cross-thread subject recall"),
    until(()=>replies("Recalled the explicitly referenced report.").find(row=>row.parent===`<${newThreadReference}@example.test>`),"cross-thread rewritten Message-ID recall"),
    until(()=>replies("Saved the fixture preference.").find(row=>row.parent===`<${remember}@example.test>`),"scoped mailbox memory save"),
    ...(bicycle ? [until(()=>replies("lubricate your bicycle chain").find(row=>row.parent===`<${bicycle}@example.test>`),"semantic source message")] : []),
  ]);

  const clarificationThread="clarification-thread";
  const clarification=incoming("Make a brief that needs one essential fixture detail.",{threadId:clarificationThread});
  const questionReply=await until(()=>replies("The outline is ready. Which fixture edition should I use?")[0],"email clarification");
  assert.equal(questionReply.threadId,clarificationThread);
  assert.equal(questionReply.parent,`<${clarification}@example.test>`);
  const emailChat=persisted("SELECT chat FROM ui_email_commands WHERE message=?",clarification).chat;
  assert.equal(persisted("SELECT COUNT(*) n FROM ui_questions WHERE chat=?",emailChat).n,0);
  const edition=incoming("Use the afternoon fixture edition.",{
    threadId:clarificationThread,inReplyTo:questionReply.rfc});
  await until(()=>replies("Here is the afternoon fixture edition.")
    .find(item=>item.parent===`<${edition}@example.test>`),"clarification follow-up in Gmail");

  incoming("Send the test recipient the fixture update.",{threadId:approvalThread,subject:"Fixture approval command"});
  const notice=await until(()=>replies("Approved fixture body.").find(item=>item.text.includes("APPROVE ")),"approval notice");
  const code=notice.text.match(/APPROVE [a-f0-9]{32}/)?.[0];
  assert(code);
  assert.doesNotMatch(notice.mime,/multipart\/alternative/);
  assert.equal(notice.threadId,approvalThread);
  assert.equal(sends.filter(item=>item.to===reader).length,0);
  const draft=(await api(secondaryPath+"/outbox")).messages.find(item=>item.message.to===reader);
  assert.equal(draft.approval_by_email,true);
  await api(secondaryPath+"/outbox/"+draft.id,{}, {status:409});
  incoming(code,{threadId:"wrong-thread",inReplyTo:notice.rfc,subject:"Wrong thread"});
  await until(()=>replies("Reply directly to the Gmail message").length,"wrong-thread rejection");
  assert.equal(sends.filter(item=>item.to===reader).length,0);
  const copiedApproval=incoming(code,{to:copiedTo,threadId:approvalThread,inReplyTo:notice.rfc,
    subject:"Re: Fixture approval command"});
  await until(()=>replies("reply only to Kageha").some(item=>item.parent===`<${copiedApproval}@example.test>`),
    "copied approval rejected");
  assert.equal(sends.filter(item=>item.to===reader).length,0);
  const approve=incoming(code+"\r\n\r\nOn Fri, Kageha wrote:\r\n> Preview",{
    threadId:approvalThread,inReplyTo:notice.rfc,subject:"Re: Fixture approval command"});
  await until(()=>replies("Gmail accepted the approved email.").find(item=>item.parent===`<${approve}@example.test>`),"approved receipt");
  const outside=sends.filter(item=>item.to===reader);
  assert.equal(outside.length,1);
  assert.equal(outside[0].text,"Approved fixture body.");
  assert.equal(outside[0].from,mailbox);
  assert.doesNotMatch(outside[0].mime,/multipart\/alternative/);

  const expirationThread="expiring-approval-thread";
  incoming("Send the test recipient an expired fixture draft.",{threadId:expirationThread,subject:"Expire approval fixture"});
  const expiring=await until(()=>replies("Expired fixture body.").find(item=>item.text.includes("APPROVE ")),"expiring approval notice");
  const expiringCode=expiring.text.match(/APPROVE [a-f0-9]{32}/)?.[0];
  assert(expiringCode);
  await until(()=>persisted("SELECT state FROM ui_email_approvals WHERE parent=?",expiring.rfc)?.state==="waiting","expiring approval ready");
  const database=new DatabaseSync(path.join(root,"state","native-chats.sqlite"));
  try {
    database.exec("PRAGMA busy_timeout=3000");
    assert.equal(database.prepare("UPDATE ui_email_approvals SET expires=1 WHERE parent=?").run(expiring.rfc).changes,1);
  } finally {database.close();}
  const expired=incoming(expiringCode,{threadId:expirationThread,inReplyTo:expiring.rfc,subject:"Re: Expire approval fixture"});
  await until(()=>replies("This approval expired").find(item=>item.parent===`<${expired}@example.test>`),"expired approval rejected");
  assert.equal(sends.filter(item=>item.to===reader).length,1);

  await stop();
  await start();
  const rememberAfterRestart=incoming("What did I say to remember for the fixture?",{
    threadId:"mail-note-read-thread",subject:"Recall a preference"});
  await until(()=>replies("Recalled the fixture mailbox preference.")
    .find(row=>row.parent===`<${rememberAfterRestart}@example.test>`),"mail memory in another thread after restart");
  if (semanticMail) {
    const semantic=incoming("What did you recommend for caring for my cycle?",{
      threadId:"bicycle-recall-thread",subject:"A question"});
    await until(()=>replies("Recalled the bicycle advice by meaning.")
      .find(row=>row.parent===`<${semantic}@example.test>`),"mailbox semantic recall");
    assert(fs.readdirSync(path.join(root,"state","components","email-memory","vectors")).length);
  }
  expireHistory=true;
  const replay=incoming(code,{threadId:approvalThread,inReplyTo:notice.rfc,subject:"Re: Fixture approval command"});
  await until(()=>replies("Gmail accepted the approved email.").find(item=>item.parent===`<${replay}@example.test>`),"duplicate approval after restart and expired cursor");
  assert.equal(sends.filter(item=>item.to===reader).length,1);
  assert.equal(mainPrompts.filter(text=>text==="&researchers Send a fixture research brief.").length,1);

  const recurringThread="schedule-reconnect-thread";
  const recurringMessage=incoming("Email me a daily fixture at 8 a.m. Vancouver time.",{threadId:recurringThread});
  const recurring=await until(async () => (await api("/api/schedules")).jobs.find(job=>job.name==="Recurring thread report"),
    "the recurring Gmail-thread schedule");
  const recurringStatus=async () => api("/api/schedules",{op:"status",id:recurring.id});
  const pairRecord=()=>JSON.parse(persisted("SELECT body FROM ui_documents WHERE kind='gmail-command-channel' AND id='home'").body);
  const pairBefore=pairRecord();
  const savedBinding=persisted("SELECT binding FROM ui_schedules WHERE id=?",recurring.id).binding;

  await api(gmail,undefined,{method:"DELETE"});
  assert.equal((await api(route)).state,"reconnect");
  const clock=new DatabaseSync(path.join(root,"state","native-chats.sqlite"));
  try {
    clock.exec("PRAGMA busy_timeout=3000");
    assert.equal(clock.prepare("UPDATE ui_schedules SET next=? WHERE id=?")
      .run(Math.floor(Date.now()/1000)-1,recurring.id).changes,1);
  } finally {clock.close();}
  await until(()=>persisted("SELECT delivery,poll_after FROM ui_schedule_runs WHERE schedule_id=?",recurring.id)?.poll_after>0,
    "a delivery attempt while Gmail was disconnected");
  assert.equal((await recurringStatus()).runs[0].delivery_state,"pending");
  assert.equal(replies("Verified recurring report.").length,0);

  await callback(await api(gmail+"/connect",{}),"owner-reconnect");
  assert.equal((await api(route)).state,"enabled");
  await callback(await api(secondaryPath+"/connect",{}),"mailbox-impostor",{status:409});
  assert.deepEqual(pairRecord().mailbox,pairBefore.mailbox);
  const reconnect=await api(secondaryPath+"/connect",{});
  const scopes=new URL(reconnect.authorization_url).searchParams.get("scope").split(" ");
  assert(scopes.includes("https://www.googleapis.com/auth/gmail.readonly"));
  assert(scopes.includes("https://www.googleapis.com/auth/gmail.send"));
  await callback(reconnect,"mailbox-reconnect");
  const renewed=pairRecord();
  assert.equal(renewed.id,pairBefore.id);
  assert.equal(renewed.started,pairBefore.started);
  assert.equal(renewed.enabled,true);
  assert.notEqual(renewed.owner.authority,pairBefore.owner.authority);
  assert.notEqual(renewed.mailbox.authority,pairBefore.mailbox.authority);
  assert.equal(persisted("SELECT binding FROM ui_schedules WHERE id=?",recurring.id).binding,savedBinding);
  const delivery=await until(async()=> {
    const {job,runs}=await recurringStatus();
    return runs[0]?.delivery_state==="sent" && job;
  }, "the existing occurrence delivered after reauthorization");
  assert.deepEqual(delivery.timing,recurring.timing);
  assert.match(delivery.next_run,/T08:00:00/);
  const recurringReplies=replies("Verified recurring report.");
  assert.equal(recurringReplies.length,1);
  assert.equal(recurringReplies[0].grant,"mailbox-reconnect");
  assert.equal(recurringReplies[0].threadId,recurringThread);
  assert.equal(recurringReplies[0].parent,`<${recurringMessage}@example.test>`);

  await verifyIncompleteReply();
  assert.equal((await api(route,{op:"pause"})).state,"paused");
  incoming("Do not run this fixture.");
  await delay(6000);
  assert.equal((await api(route)).state,"paused");
  console.log("Verified Gmail Sent proof, attachments, team follow-up, same-task iMessage delivery and uncertainty notice, scheduled email after Gmail reauthorization, approvals, and restart recovery.");
}

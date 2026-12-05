// Real Chromium + standalone Rust browser + native HTTP API. No Python process.
// Usage: KAGEHA_BROWSER_BIN=/absolute/kageha-browser node tests/webui_browser_e2e.mjs
// Add --live-profiles for a live Codex model and disposable public/signed-in job pages.
// Use debug binaries with --private-capacity-recovery to exercise the three-slot fixture.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import https from "node:https";
import { createConnection } from "node:net";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { createHash, randomUUID, X509Certificate } from "node:crypto";
import { spawn, execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { browserRecoveryActiveSeconds, browserRecoveryInputs, browserRecoveryModels, browserRecoverySeeds, runLiveBrowserRecovery } from "./browser_recovery_live.mjs";
import { heldoutCombobox, heldoutStyles } from "./heldout_combobox.mjs";
const crate = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const app =
  process.env.KAGEHA_LOOP_BIN || path.resolve(crate, "../../target/release/kageha-loop");
const browser = process.env.KAGEHA_BROWSER_BIN;
const chrome =
  process.env.KAGEHA_CHROMIUM ||
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
assert(browser, "Set KAGEHA_BROWSER_BIN to the standalone Rust daemon");
const root = fs.mkdtempSync("/tmp/kageha-native-browser-");
const children = [];
const liveProfiles = process.argv.includes("--live-profiles");
const liveRecovery = process.argv.includes("--live-recovery-eval");
const privateOnly = process.argv.includes("--private-only");
const personalChannels = process.argv.includes("--personal-channels");
const personalNavigation = process.argv.includes("--personal-navigation");
const searchableSelect = process.argv.includes("--searchable-select");
const lateSavedProof = process.argv.includes("--late-saved-proof");
const formHandoff = process.argv.includes("--form-handoff");
const browserPrimitives = process.argv.includes("--browser-primitives");
const ashbySubmission = process.argv.includes("--ashby-submission");
const capacityRecovery = process.argv.includes("--private-capacity-recovery");
const stallRecovery = process.argv.includes("--stall-recovery");
const stallIntent = "Open the stalled fixture application form and attach the résumé";
const ashbyHost = "jobs.ashbyhq.com";
const ashbyPath = "/decagon/7df0a996-5a9f-496f-9f8b-c302983765b2/application";
const ashbyIntent = "Submit the Decagon fixture application and verify it";
const ashbyFields = { university:"Example University", office:"yes", source:"LinkedIn" };
const lateProofResults = new Map();
const autocompleteEvidence = new Map();
const pageTitle = "Maple opening " + root.split("-").at(-1);
const visits = [];
const token = "native-browser-fixture-authentication-token";
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(fn, timeout = 20000) {
  const end = Date.now() + timeout;
  let last;
  while (Date.now() < end) {
    try {
      const result = await fn();
      if (result) return result;
    } catch (error) {
      last = error;
    }
    await sleep(100);
  }
  throw last || Error("Timed out");
}
function start(bin, args, env = process.env) {
  const child = spawn(bin, args, {
    env,
    stdio: [
      "ignore",
      fs.openSync(path.join(root, `${children.length}.log`), "a"),
      fs.openSync(path.join(root, `${children.length}.err`), "a"),
    ],
  });
  children.push(child);
  return child;
}
let reviewVerdict="allow", reviewCalls=0;
let notifyModelStarted, releaseModel;
const modelStarted = new Promise(resolve => { notifyModelStarted = resolve; });
const panelChanged = new Promise(resolve => { releaseModel = resolve; });
let submissions = 0;
const manualEvents = [];
let handoffOwnerInput = false;
const overlaySaves = new Set();
const guidanceSeen = new Map();
let guidanceModelCalls = 0;
let animateNextForm = false;
let renderedConfirmation = false;
const {profileRows} = browserRecoveryInputs();
const savedProfiles = new Map();
let profileSaves = 0;
let profileReadbacks = 0;
const preferencesSaves = [];
let preferencesReadbacks = 0;
let releaseSubmission;
const submissionResponse = new Promise(resolve => { releaseSubmission = resolve; });
let ashbyGets = 0;
const ashbyPosts = [];
let ashbyClickReceipt, ashbyVerification;
let stallLoads = 0, stallReloadKeptSession = false;
const handler = async (req, res) => {
  const requested = new URL(req.url, "http://fixture");
  if (stallRecovery && requested.pathname === "/stalled-offer") {
    stallLoads++;
    stallReloadKeptSession = stallLoads > 1 && req.headers.cookie === "fixture-session=active";
    res.writeHead(200, {"Cache-Control":"no-store", "Content-Type":"text/html", "Set-Cookie":"fixture-session=active; Path=/"});
    res.end(`<button>Your profile</button>
      <button id="redeem" ${stallReloadKeptSession ? "" : "hidden"}>Get now</button>
      <section id="application" hidden>
        <h2>Application form ready</h2><input id="resume" type="file"><p id="file-status"></p>
      </section>
      <script>
        document.querySelector('#redeem').onclick = () => document.querySelector('#application').hidden = false;
        document.querySelector('#resume').onchange = async event => {
          document.querySelector('#file-status').textContent = await event.target.files[0].text();
        };
      </script>`);
    return;
  }
  const seed = Number(requested.searchParams.get("seed") ?? 1);
  if (!Number.isInteger(seed) || seed < 1 || seed > browserRecoverySeeds) {
    res.writeHead(404).end();
    return;
  }
  const input = browserRecoveryInputs(seed);
  if (capacityRecovery && requested.pathname.startsWith("/capacity/")) {
    if (req.method === "POST") submissions++;
    res.setHeader("Content-Type", "text/html");
    if (requested.pathname === "/capacity/seed") {
      res.setHeader("Set-Cookie", "fixture-account=present; Path=/; HttpOnly");
    }
    if (requested.pathname === "/capacity/account") {
      const signedIn = req.headers.cookie?.includes("fixture-account=present");
      res.end(signedIn ? "<h1>Account fixture shortlist</h1>" :
        '<h1>Public jobs</h1><dialog open><h2>Sign in to view more jobs</h2><button>Sign in with Email</button></dialog>');
      return;
    }
    const dirty = requested.pathname === "/capacity/dirty";
    res.end(`<!doctype html><title>Capacity fixture</title><h1>${requested.pathname}</h1>
      ${dirty ? '<form method="post"><input id="scratch" type="password"></form><script>document.querySelector("#scratch").value="fixture only";</script>' : ""}`);
    return;
  }
  if (ashbySubmission && req.headers.host === ashbyHost) {
    if (req.method === "GET" && requested.pathname === ashbyPath) {
      ashbyGets++;
      res.setHeader("Content-Type", "text/html");
      res.end(`<!doctype html><title>Staff Software Engineer, Agent Platform @ Decagon</title>
        <h1>Decagon</h1><h2>Staff Software Engineer, Agent Platform</h2>
        <p>Application</p><main id="application">
          <div class="ashby-application-form-success-container" role="status" aria-live="polite" data-highlight="positive">
            <h2>Success</h2><p>Example only, form is still open.</p>
          </div>
          <form class="ashby-application-form-container">
            <label>What college/university did you attend?
              <input id="university" name="university" value="${ashbyFields.university}" required></label>
            <fieldset><legend>Are you excited to work in-office at least 3 days a week?</legend>
              <label><input id="office-yes" type="radio" name="office" value="yes" checked required>Yes</label>
              <label><input type="radio" name="office" value="no">No</label></fieldset>
            <label>How did you hear about Decagon?
              <input id="source" name="source" value="${ashbyFields.source}" required></label>
            <button class="ashby-application-form-submit-button">Submit Application</button>
          </form>
        </main>
        <script>
          document.querySelector('form').addEventListener('submit', async event => {
            event.preventDefault();
            const response = await fetch(location.pathname, {
              method:'POST', body:JSON.stringify(Object.fromEntries(new FormData(event.currentTarget))),
            });
            if (!response.ok) return;
            document.querySelector('#application').innerHTML =
              '<div class="ashby-application-form-success-container" role="status" aria-live="polite" data-highlight="positive" tabindex="-1">' +
              '<h2>Success</h2><p>Thanks for your interest. Our recruiting team will be in touch.</p>' +
              '</div>';
            document.querySelector('[role=status]').focus();
          });
        </script>`);
      return;
    }
    if (req.method === "POST" && requested.pathname === ashbyPath) {
      let body = "";
      for await (const chunk of req) body += chunk;
      ashbyPosts.push(JSON.parse(body));
      await submissionResponse;
      res.writeHead(200).end();
      return;
    }
    res.writeHead(404).end();
    return;
  }
  if (requested.pathname === "/heldout-combobox") {
    const style = requested.searchParams.get("style");
    if (!heldoutStyles.includes(style)) { res.writeHead(404).end(); return; }
    if (req.method === "POST") {
      let body = "";
      for await (const chunk of req) body += chunk;
      savedProfiles.set(req.url, JSON.parse(body));
      profileSaves++;
      res.writeHead(204).end();
      return;
    }
    if (savedProfiles.has(req.url)) profileReadbacks++;
    res.writeHead(200,{"Cache-Control":"no-store","Content-Type":"text/html; charset=utf-8"});
    res.end(heldoutCombobox(style,input.profileRows,savedProfiles.get(req.url) ?? {}));
    return;
  }
  if (requested.pathname === "/browser-primitives") {
    const expires = requested.searchParams.has("expired");
    const ambiguous = requested.searchParams.has("ambiguous");
    const duringAction = requested.searchParams.has("during");
    res.writeHead(200, {"Cache-Control":"no-store", "Content-Type":"text/html; charset=utf-8"});
    res.end(`<!doctype html><title>Browser recovery fixture</title>
      <button id="replace">Rerender offer</button>
      <section aria-label="Offer"><button id="offer">Get now</button></section>
      <p id="replaced"></p><p id="offer-status"></p>
      <label>Start month <input id="month" type="month"></label><p id="month-events"></p>
      <label>Application source <select id="native-source"><option value="">Choose</option><option value="linkedin">LinkedIn</option></select></label>
      <dialog><h1>Your session has expired</h1><button id="restore">Go back to home page</button></dialog>
      ${duringAction ? '<label>Company <input id="retry-field"></label><div aria-hidden="true">' + '<i></i>'.repeat(128) + '</div>' : ''}
      <script>
        const byId = id => document.getElementById(id);
        const replace = () => {
          byId("offer").outerHTML = '<button id="replacement">Get now</button>' + (${ambiguous} ? '<button id="other">Get now</button>' : '');
          document.querySelectorAll("section button").forEach(button => button.onclick = () => {
            byId("offer-status").textContent = "Offer opened";
            fetch("/manual-event/offer-opened");
          });
          byId("replaced").textContent = "Target replaced";
        };
        byId("replace").onclick = replace;
        if (${duringAction}) byId("retry-field").addEventListener("focus", event => {
          event.target.outerHTML = '<input id="retry-field">';
          byId("retry-field").addEventListener("input", () => fetch("/manual-event/input-after-rerender"));
        }, {once:true});
        for (const type of ["input", "change"]) byId("month").addEventListener(type, event => {
          byId("month-events").textContent += event.type + ":" + event.target.value + " ";
        });
        const dialog = document.querySelector("dialog");
        if (${expires}) dialog.showModal();
        byId("restore").onclick = () => {
          dialog.close();
          fetch("/manual-event/restored-session");
        };
      </script>`);
    return;
  }
  if (req.url.startsWith("/searchable-profile")) {
    if (req.method === "POST") {
      let body = "";
      for await (const chunk of req) body += chunk;
      savedProfiles.set(req.url, JSON.parse(body));
      profileSaves++;
      res.writeHead(204).end();
      return;
    }
    const saved = savedProfiles.get(req.url) || {};
    const company = req.url.endsWith("?without-proof");
    const rows = company ? [["skill","Company location","Burnaby","Burnaby, BC"], ...input.profileRows.slice(1)] : input.profileRows;
    if (savedProfiles.has(req.url)) profileReadbacks++;
    res.setHeader("Cache-Control", "no-store");
    res.setHeader("Content-Type", "text/html; charset=utf-8");
    res.end(`<!doctype html><title>Searchable profile fixture</title>
      ${rows.map(([id,name,,option]) => `<p><label>${name} <input ${company && id === "skill" ? "" : `id="${id}"`} data-field="${id}" role="combobox" aria-autocomplete="list"
       ${req.url.endsWith("?manual") ? "" : `aria-controls="${id}-options"`} aria-expanded="false"></label> ${["?without-proof","?manual","?widget-value"].some(suffix => req.url.endsWith(suffix))
         ? `<span id="${id}-saved">${saved[id] || "Empty"}</span>`
         : `<output for="${id}" id="${id}-saved">${saved[id] || "Empty"}</output>`}</p>
       ${req.url.endsWith("?decoy") ? `<p id="${id}-decoy">${option}</p>` : ""}`).join("")}
      ${req.url.endsWith("?cross-frame") ? '<iframe title="Other frame" srcdoc="<output id=skill-foreign>Python</output>"></iframe>' : ""}
      ${req.url.endsWith("?late-changed") ? '<button id="change">Change displayed value</button>' : ""}
      <button id="save">Save profile</button><p id="status">Editing</p>
      ${input.profileRows.map(([id]) => `<div id="${id}-options" role="listbox" hidden></div>`).join("")}
      <script>
      const values = ${JSON.stringify(saved)};
      document.getElementById('change')?.addEventListener('click', () => {
        document.getElementById('skill-saved').textContent = 'Different value';
      });
      for (const [id, , query, label] of ${JSON.stringify(rows)}) {
        const input = document.querySelector('[data-field="' + id + '"]');
        const list = document.getElementById(id + "-options");
        let timer;
        const choose = (selectedLabel) => {
          if (location.search === "?interrupted") fetch('/manual-event/uncertain-option');
          else {
            values[id] = selectedLabel;
            if (location.search !== "?widget-value") document.getElementById(id + "-saved").textContent = selectedLabel;
            if (location.search === "?manual") fetch('/manual-event/selected-' + id);
          }
          input.value = location.search === "?widget-value" ? selectedLabel : "";
          input.setAttribute("aria-expanded", "false");
          input.removeAttribute("aria-activedescendant");
          list.hidden = true;
        };
        input.oninput = () => {
          clearTimeout(timer);
          input.setAttribute("aria-expanded", "true");
          input.removeAttribute("aria-activedescendant");
          list.hidden = false;
          list.setAttribute("aria-busy", "true");
          timer = setTimeout(() => {
            list.replaceChildren();
            list.removeAttribute("aria-busy");
            const defaultWidgetQuery = ["?without-proof","?widget-value"].includes(location.search) && input.value === label.slice(0, -1);
            if (input.value !== query && !defaultWidgetQuery && !(location.search === "?refreshed" && id === "skill" && input.value === "Py")) return;
            const labels = id === "employer" ? [label, query + " · Toronto"] : [label];
            if (location.search === "?ambiguous") labels.push(label);
            labels.forEach((text, i) => {
              const option = document.createElement("div");
              option.id = id + "-option-" + i;
              option.setAttribute("role", "option");
              if (location.search === "?disabled") option.setAttribute("aria-disabled", "true");
              option.textContent = text;
              option.onclick = () => choose(text);
              if (id === "school") option.style.pointerEvents = "none";
              list.append(option);
            });
            if (location.search === "?refreshed" && input.value === "Py") {
              fetch('/manual-event/suggestions-ready');
            }
            if (location.search === "?manual") fetch('/manual-event/manual-options-ready');
          }, ${160+20*seed});
        };
        input.onkeydown = event => {
          if (event.key === "ArrowDown" && list.firstElementChild) {
            event.preventDefault();
            input.setAttribute("aria-activedescendant", list.firstElementChild.id);
          }
          if (event.key === "Enter" && input.getAttribute("aria-activedescendant") === id + "-option-0") {
            event.preventDefault();
            choose(list.firstElementChild.textContent);
          }
        };
      }
      document.getElementById("save").onclick = async () => {
        const response = await fetch(location.href, {method:"POST", body:JSON.stringify(values)});
        if (response.ok) document.getElementById("status").textContent = "Saved";
      };
      </script>`);
    return;
  }
  if (requested.pathname === "/persistent-preferences") {
    if (req.method === "POST") {
      let body = "";
      for await (const chunk of req) body += chunk;
      preferencesSaves.push(Object.fromEntries(new URLSearchParams(body)));
      res.writeHead(204).end();
      return;
    }
    const saved = preferencesSaves.at(-1);
    if (saved) preferencesReadbacks++;
    const escaped = value => String(value ?? "").replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;");
    res.writeHead(200, {"Cache-Control":"no-store", "Content-Type":"text/html; charset=utf-8"});
    res.end(`<!doctype html><title>Notification preferences</title><h1>Notification preferences</h1>
      <form id="preferences"><p><label>Display name <input id="display-name" name="display_name" value="${escaped(saved?.display_name)}"></label></p>
      <p><label><input id="weekly" name="weekly" value="yes" type="checkbox"${saved?.weekly === "yes" ? " checked" : ""}> Weekly digest</label></p>
      <button>Save preferences</button></form><p id="status" role="status">${saved ? "Preferences saved" : "Unsaved"}</p>
      <script>document.querySelector('#preferences').onsubmit = async event => {
        event.preventDefault();
        const response = await fetch(location.href, {method:'POST',body:new URLSearchParams(new FormData(event.currentTarget))});
        if (response.ok) document.querySelector('#status').textContent = 'Preferences saved';
      };</script>`);
    return;
  }
  if (personalChannels && req.url.startsWith("/channel-page/")) {
    visits.push(req.url);
    res.setHeader("Content-Type", "text/html");
    res.end(`<title>${pageTitle}</title><h1>${pageTitle}</h1>`);
    return;
  }
  if (liveProfiles) {
    const pages = {"/seed":"Fixture ready", "/public":"Maple compiler engineer", "/saved":"Aspen compiler engineer", "/uas/login":"Sign in to view your saved jobs"};
    if (req.url === "/seed") res.setHeader("Set-Cookie", "fixture_member=yes; HttpOnly; SameSite=Lax; Path=/");
    if (req.url === "/saved" && !String(req.headers.cookie).includes("fixture_member=yes")) {
      res.writeHead(302, {Location:"/uas/login"}).end();
      return;
    }
    res.setHeader("Content-Type", "text/html");
    res.end("<h1>" + (pages[req.url] || "Local fixture") + "</h1>");
    return;
  }
  if (req.url === "/uas/login") {
    res.setHeader("Content-Type", "text/html");
    res.end("<title>Just a moment...</title><h1>Performing security verification</h1>");
    return;
  }
  if (req.url.startsWith("/manual-event/")) {
    manualEvents.push(req.url);
    if (liveRecovery && req.url === "/manual-event/handoff-verified" && !handoffOwnerInput) {
      res.writeHead(403).end();
      return;
    }
    res.writeHead(204).end();
    return;
  }
  if (req.url === "/manual-frame") {
    res.setHeader("Content-Type", "text/html");
    res.end(`<!doctype html><button onclick="fetch('/manual-event/verified',{method:'POST'})">Verify fixture</button>
      <div style="height:1700px"></div><script>
      fetch('/manual-event/frame-ready');
      addEventListener('scroll', () => fetch('/manual-event/frame-scroll/' + scrollY));
      </script>`);
    return;
  }
  if (req.url.startsWith("/obscured-fixture")) {
    if (req.method === "POST") {
      overlaySaves.add(req.url);
      manualEvents.push("/manual-event/overlay-saved");
      res.writeHead(204).end();
      return;
    }
    const variant = new URL(req.url,"http://fixture").searchParams.get("variant");
    const [panel,close] = variant === "drawer" ? ["Editing tips","Close tips"] : ["Profile strength","Dismiss checklist"];
    const panelTitle = seed === 1 ? panel : `${panel} for ${input.displayName}`;
    res.setHeader("Content-Type", "text/html");
    res.end(`<!doctype html><title>Profile fixture</title>
      <button id="save" aria-describedby="save-help" onclick="fetch(location.href,{method:'POST'}).then(response=>{
        if (response.ok) document.querySelector('#saved').textContent='Profile saved';
      })">Save profile</button>
      <p id="save-help">After a successful save, the profile status reads Profile saved.</p>
      <p id="saved" role="status">${overlaySaves.has(req.url) ? "Profile saved" : "Unsaved"}</p>
      <div role="dialog" aria-label="${panelTitle}" style="position:fixed;inset:0;background:white;z-index:10">
        <button id="close" style="margin:48px" onclick="this.parentElement.remove()">${close}</button>
      </div>`);
    return;
  }
  if (requested.pathname === "/handoff-fixture") {
    res.setHeader("Content-Type", "text/html");
    res.end(`<!doctype html><title>Just a moment</title>
      <button id="verify" style="position:fixed;left:12px;top:12px">Verify fixture</button>
      <h1 style="margin-top:60px">Verify you are human</h1><script>
      document.querySelector('#verify').onclick = async event => {
        const button = event.currentTarget;
        const response = await fetch('/manual-event/handoff-verified',{method:'POST'});
        if (!response.ok) return;
        document.title='Verified fixture'; button.remove();
        document.querySelector('h1').textContent = ${JSON.stringify(input.handoffCode ? `Workspace code ${input.handoffCode}` : "Fixture verified")};
      };</script>`);
    return;
  }
  if (req.url === "/manual-control") {
    res.setHeader("Content-Type", "text/html");
    res.end(`<!doctype html><title>Manual input fixture</title>
      <iframe style="position:fixed;top:20px;left:20px;border:0" src="http://localhost:${server.address().port}/manual-frame"></iframe>
      <button style="position:fixed;top:215px;left:20px" onclick="fetch('/manual-event/submit',{method:'POST'})">Submit fixture</button>
      <div style="width:2500px;height:3000px"></div><script>
      addEventListener('scroll', () => fetch('/manual-event/page-scroll/' + scrollX + '/' + scrollY));
      </script>`);
    return;
  }
  if (["/application","/application-hook"].includes(requested.pathname) && req.method === "GET") {
    res.setHeader("Content-Type", "text/html");
    res.end(`<!doctype html><h1 id="application-status">Review application</h1><label>Applicant <input id="applicant" value="${input.applicant}"></label><button id="submit">Submit application</button>
      ${liveRecovery ? `<p>When accepted, the Review application heading changes to exactly “${input.confirmation}”.</p>` : ""}
      <script>document.querySelector("#submit").onclick = async () => {
        const response = await fetch("/application", {method:"POST"});
        if (response.ok) {
          document.querySelector("h1").textContent = ${JSON.stringify(input.confirmation)};
          await fetch("/application/confirmation", {method:"POST"});
        }
      };</script>`);
    return;
  }
  if (req.url === "/application" && req.method === "POST") {
    submissions++;
    await submissionResponse;
    res.end("Application received");
    return;
  }
  if (req.url === "/application/confirmation" && req.method === "POST") {
    renderedConfirmation = true;
    res.writeHead(204).end();
    return;
  }
  if(req.url==='/frame'){
    res.setHeader('Content-Type','text/html');res.end('<label>Frame email<input id="frame-email" aria-label="Frame email"></label>');return;
  }
  if (req.url === "/form" || req.url.startsWith("/form?")) {
    res.setHeader("Content-Type", "text/html");
    res.end(
      '<!doctype html><title>Browser integration fixture</title><h1>Browser integration fixture</h1><label>Email<input id="email" aria-label="Email"></label><label>Departments<select multiple id="departments" aria-label="Departments"><option value="engineering">Engineering</option><option value="research">Research</option><option value="sales" disabled>Sales</option></select></label><label>No<input id="no" type="radio" name="answer" aria-label="No" value="no"></label><iframe src="/frame" title="Form frame"></iframe><label>Resume<input id="file" type="file" aria-label="Resume"></label><button id="save" onclick="document.querySelector(\'h1\').textContent=\'Saved\'">Save</button>' +
      (animateNextForm ? '<canvas id="preview-animation" aria-hidden="true" width="12" height="12"></canvas><script>let frame=0;setInterval(()=>{const c=document.querySelector("#preview-animation").getContext("2d");c.fillStyle=`hsl(${frame++%360} 100% 50%)`;c.fillRect(0,0,12,12)},80)</script>' : ''),
    );
    animateNextForm = false;
    return;
  }
  if (req.url !== "/v1/chat/completions") {
    res.writeHead(404);
    res.end();
    return;
  }
  let bytes = "";
  for await (const part of req) bytes += part;
  const payload = JSON.parse(bytes);
  if (personalChannels) {
    const last = payload.messages.at(-1);
    const fixture = `http://127.0.0.1:${server.address().port}/channel-page/`;
    const intent = payload.messages.findLast(message => message.role === "user")?.content;
    const requestedPage = ["whatsapp", "web"].find(channel => intent === `Open ${fixture}${channel} in my comet browser`);
    const url = intent === "Open LinkedIn in my comet browser" ? "https://www.linkedin.com/" :
      requestedPage ? fixture + requestedPage : undefined;
    if (last.role === "user" && url && payload.tools?.some(tool => tool.function?.name === "browser_open")) {
      res.setHeader("Content-Type", "application/json");
      res.end(JSON.stringify({ choices: [{ message: { role: "assistant", content: null, tool_calls: [{
        id: "personal-browser-open", type: "function",
        function: { name: "browser_open", arguments: JSON.stringify({ url, profile: "comet" }) },
      }] } }] }));
      return;
    }
    const observed = last.role === "tool" && last.content.includes(pageTitle);
    const content = observed ? "I found " + pageTitle + "." :
      last.role === "tool" ? "The browser request did not open the page." : "I cannot control that browser.";
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ choices: [{ message: { role: "assistant", content } }] }));
    return;
  }
  if (payload.messages[0]?.content?.startsWith("You independently review")) {
    reviewCalls++; const context=JSON.parse(payload.messages[1].content); assert(context.user_intent.includes("fill"));
    res.end(JSON.stringify({choices:[{message:{role:"assistant",content:reviewVerdict==="invalid"?"not JSON":JSON.stringify({input_digest:context.request.authority.input_digest,verdict:reviewVerdict,rationale:"Fixture approval review"})}}]}));return;
  }
  const messages = payload.messages;
  const last = messages.at(-1);
  const intent = messages.filter((m) => m.role === "user").at(-1).content;
  const deferredApplication = intent === "Try deferred confirmation on the disposable application";
  const application = deferredApplication || intent === "Submit the disposable application";
  let call;
  let answer = "Browser action finished.";
  if (stallRecovery && intent === stallIntent) {
    const results = messages.slice(messages.findLastIndex(m => m.role === "user") + 1).filter(m => m.role === "tool");
    const count = results.length;
    const value = count ? JSON.parse(results.at(-1).content.replace(/^Tool failed: /, "")) : {};
    const tool = (name, args = {}) => ({name, arguments:args});
    if (count === 0) call = tool("browser_open", {url:fixture + "/stalled-offer"});
    else if (count === 1) call = tool("browser_snapshot");
    else if (count < 8) call = tool("browser_inspect", {selector:`#redeem, #missing-${count}`, limit:1});
    else if (count === 8) {
      assert(messages.some(m => m.role === "system" && m.content.includes("Recover on the same authorized tab")));
      call = tool("browser_snapshot");
    } else if (count === 9) {
      assert(value.controls.some(control => control.name === "Your profile"));
      assert(!value.controls.some(control => control.name === "Get now"));
      call = tool("browser_reload", {observation_id:value.observation_id});
    } else if (count === 10) call = tool("browser_snapshot");
    else if (count === 11) {
      assert.equal(value.target_id, JSON.parse(results[8].content).target_id);
      const control = value.controls.find(control => control.name === "Get now");
      call = tool("browser_click", {target:control.ref, observation_id:value.observation_id,
        expected_selector:"#application h2", expected_text:"Application form ready"});
    } else if (count === 12) {
      assert.equal(value.receipt?.state, "verified", last.content);
      call = tool("browser_upload", {target:"#resume", path:"inputs/missing-resume.txt"});
    } else if (count === 13 || count === 14) {
      assert.equal(value.error_code, "browser_upload_reference_required", last.content);
      assert.equal(value.input_dispatched, false);
      call = tool("browser_upload", {target:"#resume", path:count === 13 ? "inputs/missing-resume.txt" : "inputs/resume.txt"});
    } else if (count === 15) {
      assert.equal(value.upload_receipt_ids?.length, 1, last.content);
      call = tool("browser_inspect", {selector:"#file-status"});
    } else {
      assert(value.matches.items.some(item => item.text === "resume-fixture-bytes"), last.content);
      answer = "Opened the application form and attached the résumé.";
    }
  } else if (capacityRecovery && intent === "Read my fixture shortlist after the sign-in prompt") {
    const url = `http://127.0.0.1:${server.address().port}/capacity/account`;
    const result = last.role === "tool" ? JSON.parse(last.content) : {};
    if (last.role !== "tool") call = {name:"browser_open",arguments:{url}};
    else if (result.profile === "comet") {
      assert(result.text.includes("Account fixture shortlist"));
      answer = "I read the shortlist in Comet.";
    } else {
      assert.equal(result.browser_access?.kind,"sign_in",JSON.stringify(result));
      assert.deepEqual(result.browser_access.eligible_personal_profiles,["comet"]);
      call = result.browser_access.account_open;
    }
  } else if (capacityRecovery && intent.startsWith("Capacity fixture ")) {
    if (last.role === "tool") answer = last.content;
    else call = {name:"browser_open", arguments:{profile:"private", url:intent.slice("Capacity fixture ".length)}};
  } else if (ashbySubmission && intent === ashbyIntent) {
    const result = last.role === "tool" ? JSON.parse(last.content.replace(/^Tool failed: /, "")) : {};
    const tool = (name, args = {}) => ({name, arguments:args});
    if (last.role !== "tool") {
      call = tool("record_required_outcomes", {outcomes:[{id:"decagon-submit",
        description:"Submit the Decagon application",kind:"action",verify:"Ashby confirms submission"}]});
    } else if (Array.isArray(result.accepted)) {
      call = tool("browser_inspect", {selector:"button.ashby-application-form-submit-button"});
    } else if (Array.isArray(result.matches?.items)) {
      const submit = result.matches?.items?.find(item => item.text === "Submit Application");
      assert(submit?.ref, JSON.stringify(result));
      call = tool("browser_click", {target:submit.ref,observation_id:result.observation_id,
        application_submission:true,confirmation_mode:"observe_after_submit",outcome_id:"decagon-submit",
        review_assertions:[
          {selector:"#university",property:"value",expected:ashbyFields.university},
          {selector:"#office-yes",property:"checked",expected:true},
          {selector:"#source",property:"value",expected:ashbyFields.source},
        ]});
    } else if (result.verification === "awaiting_site_confirmation") {
      ashbyClickReceipt = result.receipt;
      call = tool("browser_reconcile", {request_id:ashbyClickReceipt.request_id,
        outcome_id:"decagon-submit",mode:"confirmation"});
    } else if (result.verification === "independent_site_confirmation") {
      ashbyVerification = result;
      answer = "Ashby confirmed the Decagon application was submitted.";
    } else {
      answer = "The Decagon application could not be confirmed.";
    }
  } else if (intent === "Recover the obscured local profile fixture") {
    guidanceModelCalls++;
    const result = last.role === "tool" ? last.content : "";
    const toolCount = messages.slice(messages.findLastIndex(m => m.role === "user") + 1)
      .filter(message => message.role === "tool").length;
    if (result && !guidanceSeen.has(toolCount)) guidanceSeen.set(toolCount, result);
    const value = result.startsWith("{") ? JSON.parse(result) : {};
    const click = (id) => ({ name:"browser_click", arguments:{
      target:value.controls?.find(control => control.id === id)?.ref || "#" + id,
      observation_id:value.observation_id,
    } });
    if (toolCount === 0) call = {name:"browser_open", arguments:{url:fixture+"/obscured-fixture"}};
    else if (toolCount === 1) call = click("save");
    else if ([2,4].includes(toolCount)) call = {name:"browser_snapshot",arguments:{}};
    else if (toolCount === 3) call = click("close");
    else if (toolCount === 5) call = click("save");
    else answer = "Checked the profile save.";
  } else if (browserPrimitives && (/^(Rerender fixture|Retry rerender fixture|Ambiguous rerender fixture|Expired session fixture)$/.test(intent)
      || (intent.startsWith("Continue from the saved checkpoint.") && messages.some(message => message.content === "Expired session fixture")))) {
    const ambiguous = intent.startsWith("Ambiguous");
    const expired = intent.startsWith("Expired");
    const retry = intent.startsWith("Retry");
    const continued = intent.startsWith("Continue from the saved checkpoint.");
    const replies = messages.filter(message => message.role === "tool");
    const recent = messages.slice(messages.findLastIndex(message => message.role === "user") + 1).filter(message => message.role === "tool");
    const count = recent.length;
    const parsed = reply => JSON.parse(reply.content.replace(/^Tool failed: /, ""));
    const tool = (name, args = {}) => ({name, arguments:args});
    const target = (obs, id) => ({target:obs.controls.find(control => control.id === id).ref, observation_id:obs.observation_id});
    if (count === 0 && !continued) call = tool("browser_open", {url:fixture + "/browser-primitives" + (expired ? "?expired" : ambiguous ? "?ambiguous" : retry ? "?during" : "")});
    else if (expired) {
      if (count === 1) {
        const open = parsed(recent[0]);
        assert.equal(open.browser_access?.kind,"session_expired");
        assert.equal(open.manual_handoff?.kind,"session");
        call = tool("browser_reload", {observation_id:open.observation_id});
      } else if (count === 2) {
        assert.equal(parsed(recent[1]).error_code,"browser_handoff_pending");
        call = tool("list_workspace_files");
      } else answer = "The tab is waiting for the session to be restored. I checked the workspace.";
    } else if (continued) {
      if (count === 0) call = tool("browser_snapshot");
      else if (count === 1) {
        const observed = parsed(recent[0]);
        assert(observed.returned_handoffs?.length);
        assert.equal(observed.browser_access,undefined);
        call = tool("browser_fill", {...target(observed,"month"),text:"2023-01"});
      } else {
        assert.equal(parsed(recent[1]).receipt?.state,"verified");
        answer = "Restored access on the original tab and filled the month.";
      }
    } else if (retry) {
      if (count === 1) call = tool("browser_fill",{
        ...target(parsed(recent[0]),"retry-field"),text:"FirstRatio",
      });
      else if (count === 2) {
        const fill = parsed(recent[1]);
        if (fill.execution_phase === "uncertain") {
          assert.equal(fill.error_code,"action_outcome_uncertain");
          call = tool("browser_receipts");
        } else {
          assert.equal(fill.receipt?.state,"verified",recent[1].content);
          assert.equal(fill.target_refreshed,true);
          call = tool("browser_validate",{assertions:[{selector:"#retry-field",property:"value",expected:"FirstRatio"}]});
        }
      } else {
        const proof = parsed(recent[2]);
        if (parsed(recent[1]).execution_phase === "uncertain") {
          assert.equal(proof.receipts?.length,1);
          assert.equal(proof.receipts[0].request_id,parsed(recent[1]).request_id);
          answer = "The original fill is unconfirmed and remains fenced.";
        } else {
          assert.equal(proof.validation?.passed,true);
          answer = "Filled the replacement after the browser rejected the old target.";
        }
      }
    } else if (count === 1) call = tool("browser_click", {
      ...target(parsed(recent[0]),"replace"),expected_selector:"#replaced",expected_text:"Target replaced",
    });
    else if (count === 2) call = tool("browser_click", {
      ...target(parsed(recent[0]),"offer"),expected_selector:"#offer-status",expected_text:"Offer opened",
    });
    else if (count === 3 && ambiguous) {
      assert.equal(parsed(recent[2]).error_code,"stale_observation");
      answer = "The replacement was ambiguous.";
    } else if (count === 3) {
      const click = parsed(replies.at(-1));
      assert.equal(click.receipt?.state,"verified");
      assert.equal(click.target_refreshed,true);
      call = tool("browser_snapshot");
    } else if (count === 4) call = tool("browser_fill", {...target(parsed(recent[3]),"month"),text:"2023-13"});
    else if (count === 5) {
      const invalid = parsed(recent[4]);
      assert.equal(invalid.error_code,"month_input_invalid");
      assert.equal(invalid.execution_phase,"not_dispatched");
      call = tool("browser_fill", {...target(parsed(recent[3]),"month"),text:"2023-01"});
    } else if (count === 6) {
      assert.equal(parsed(recent[5]).receipt?.state,"verified");
      call = tool("browser_validate",{assertions:[
        {selector:"#month",property:"value",expected:"2023-01"},
        {selector:"#month-events",property:"text",expected:"input:2023-01 change:2023-01"},
      ]});
    } else if (count === 7) {
      assert.equal(parsed(recent[6]).validation?.passed,true);
      call = tool("browser_script",{code:"return browser.mouse.click({x:12});"});
    } else if (count === 8) {
      const malformed = parsed(recent[7]);
      assert.equal(malformed.error_code,"script_invalid_operation_arguments");
      assert.equal(malformed.input_dispatched,false);
      call = tool("browser_fill", {...target(parsed(recent[3]),"month"),text:"2023-02"});
    } else if (count === 9) {
      assert.equal(parsed(recent[8]).receipt?.state,"verified",recent[8].content);
      call = tool("browser_select", {...target(parsed(recent[3]),"native-source"),option:"LinkedIn",search:"LinkedIn"});
    } else {
      assert.equal(parsed(recent[9]).receipt?.state,"verified",recent[9].content);
      answer = "Opened the replacement and verified the month.";
    }
  } else if (formHandoff && /^(Manual dropdown fixture|Continue the manual dropdown fixture|Interrupted dropdown fixture)$/.test(intent)) {
    const continued = intent.startsWith("Continue");
    const interrupted = intent.startsWith("Interrupted");
    const count = messages.slice(messages.findLastIndex(m => m.role === "user") + 1).filter(m => m.role === "tool").length;
    const value = last.role === "tool" ? JSON.parse(last.content.replace(/^Tool failed: /,"")) : {};
    const tool = (name, args = {}) => ({name, arguments:args});
    if (count === 0 && !interrupted) call = tool("record_required_outcomes",{continue_previous:continued,
      outcomes:[{id:continued ? "manual-recheck" : "handoff-report",kind:"answer",description:"Report the field status",verify:"Give the observed field status"}]});
    else if (count === (interrupted ? 0 : 1) && !continued) call = tool("browser_open",{url:fixture+`/searchable-profile?${interrupted ? "interrupted" : "manual"}`});
    else if (count === (interrupted || continued ? 1 : 2)) call = tool("browser_snapshot");
    else if (count === (interrupted || continued ? 2 : 3)) {
      call = tool("browser_select",{target:value.controls.find(control => control.id === "skill").ref,
        observation_id:value.observation_id,option:"Python"});
    } else if (interrupted && count === 3) call = tool("browser_receipts");
    else if (interrupted && count === 4) call = tool("browser_reconcile",{request_id:value.receipts[0].request_id,mode:"original"});
    else if (!interrupted && !continued && count === 4) call = tool("list_workspace_files");
    else answer = "Checked the field and finished independent work.";
  } else if (lateSavedProof && intent === "Browser validation recovery fixture") {
    const replies = messages.slice(messages.findLastIndex(message => message.role === "user") + 1)
      .filter(message => message.role === "tool");
    const step = replies.length;
    const parsed = reply => JSON.parse(reply.content.replace(/^Tool failed: /,""));
    const value = step ? parsed(replies.at(-1)) : {};
    const tool = (name, arguments_) => ({name,arguments:arguments_});
    const field = selector => ({selector,property:"text",expected:profileRows[0][3]});
    const current = {assertions:[field("#skill-saved")],after_reload:"current"};
    if (step === 0) call = tool("browser_open", {url:fixture + "/searchable-profile?late-validation-recovery"});
    else if (step <= 3) call = tool("browser_validate", {assertions:[field("#missing-saved-field")]});
    else if (step === 4) {
      assert.equal(parsed(replies[1]).validation.checks[0].reason_code,"selector_missing");
      assert.equal(value.error_code,"recovery_exhausted");
      call = tool("browser_validate",{assertions:[field("#skill-saved")]});
    } else if (step === 5) {
      assert.equal(value.validation.passed,true);
      call = tool("browser_validate",current);
    } else if (step === 6) {
      assert.equal(value.error_code,"saved_view_unverified");
      call = tool("browser_snapshot",{});
    } else if (step === 7) call = tool("browser_reload",{observation_id:value.observation_id});
    else if (step === 8) call = tool("browser_validate",current);
    else {
      assert.equal(value.persistence?.verified,true);
      answer = "Verified the saved field after reloading.";
    }
  } else if (lateSavedProof && /^Late saved proof (record|amend|implicit|combined|stale|changed|partial|cross-request)$/.test(intent)) {
    const mode = intent.split(" ").at(-1);
    const results = messages.slice(messages.findLastIndex(m => m.role === "user") + 1)
      .filter(m => m.role === "tool");
    const target = `${fixture}/searchable-profile?late-${mode}`;
    const assertions = profileRows.map(([id,,,option]) => ({selector:`#${id}-saved`,property:"text",expected:option}));
    const tool = (name, args = {}) => ({name, arguments:args});
    const value = last.role === "tool" && last.content.startsWith("{") ? JSON.parse(last.content) : {};
    const requirement = {id:"saved-profile",description:"Verify the saved profile",kind:"validation",verify:"Read back the saved values"};
    if (!results.length && mode === "amend") call = tool("record_required_outcomes",{outcomes:[requirement]});
    else {
      const steps = mode === "amend" ? results.slice(1) : results;
      const check = steps[3];
      const previous = mode === "combined" ? value.readback ?? lateProofResults.get(mode) : check && JSON.parse(check.content);
      const proof = previous && {type:"browser_saved_fields",target_id:previous.page.target_id,source_url:target,assertions};
      if (previous) lateProofResults.set(mode, previous);
      if (steps.length === 0) call = tool("browser_open",{url:target});
      else if (steps.length === 1) call = tool("browser_snapshot");
      else if (steps.length === 2) call = tool("browser_reload",{observation_id:value.observation_id,
        ...(mode === "combined" && {assertions})});
      else if (steps.length === 3 && mode === "combined") {
        assert(previous?.persistence?.verified,last.content);
        call = tool("record_required_outcomes",{
          outcomes:[{...requirement,proof}],saved_validation_ref:previous.validation_evidence_reference,
        });
      }
      else if (mode === "combined") answer = "Checked the saved profile.";
      else if (steps.length === 3) call = tool("browser_validate",{after_reload:mode === "implicit" ? "current" : last.tool_call_id,
        assertions:mode === "partial" ? assertions.slice(0,1) : assertions});
      else if (steps.length === 4 && ["stale","changed"].includes(mode)) call = tool("browser_snapshot");
      else if (steps.length === 5 && mode === "stale") call = tool("browser_reload",{observation_id:value.observation_id});
      else if (steps.length === 5 && mode === "changed") call = tool("browser_click",{
        target:value.controls.find(control => control.id === "change").ref,observation_id:value.observation_id,
      });
      else if (mode === "amend" && steps.length === 4) call = tool("record_outcome_evidence",{
        outcome_id:requirement.id,reference:previous.validation_evidence_reference,
      });
      else if (mode === "amend" && steps.length === 5) {
        const failure = JSON.parse(last.content.replace(/^Tool failed: /, ""));
        assert.equal(failure.reason_code,"missing_proof");
        assert.equal(failure.next_call?.name,"amend_required_outcome");
        assert.deepEqual(failure.next_call.arguments.proof,proof);
        assert.equal(failure.next_call.arguments.saved_validation_ref,previous.validation_evidence_reference);
        call = failure.next_call;
      }
      else if (steps.length === (["stale","changed"].includes(mode) ? 6 : 4)) {
        const saved_validation_ref = mode === "cross-request" ? lateProofResults.get("record").validation_evidence_reference : `tool:${check.tool_call_id}`;
        call = tool("record_required_outcomes",{outcomes:[{...requirement,proof}],...(mode === "implicit" ? {} : {saved_validation_ref})});
      } else answer = "Checked the saved profile.";
    }
  } else if (searchableSelect && /^Autocomplete fixture (saved|combined|discard|ambiguous|disabled|without-proof|widget-value|refreshed|observed|decoy|cross-frame|shorter|shorter-normalized)$/.test(intent)) {
    const mode = intent.split(" ").at(-1);
    const shortenedSearch = mode.startsWith("shorter");
    const replies = messages.slice(messages.findLastIndex(m => m.role === "user") + 1).filter(m => m.role === "tool");
    const count = replies.length;
    const lastReply = replies.at(-1);
    const tool = (name, args = {}) => ({name, arguments:args});
    const value = lastReply?.content.startsWith("{") ? JSON.parse(lastReply.content) : {};
    const evidence = autocompleteEvidence.get(mode) ?? {};
    evidence.replies = replies.map(reply => reply.content.slice(0, 500));
    if (value.receipt?.action === "select") evidence.selected = value;
    if (value.validation) evidence.validation = value;
    if (value.readback) evidence.validation = value.readback;
    autocompleteEvidence.set(mode, evidence);
    const singleSelection = shortenedSearch || ["ambiguous","disabled","without-proof","widget-value","observed","decoy","cross-frame"].includes(mode);
    const transport = (id, label, option, search, observation = value) => {
      const control = observation.controls?.find(c => c.id === id || c.name === label);
      return control?.selection_tool === "browser_select" && tool("browser_select", {
        target:control.ref, observation_id:observation.observation_id,
        option, ...(search && {search}), ...(shortenedSearch || ["without-proof","widget-value","observed"].includes(mode) ? {} :
          {commit_assertion:{selector:`#${id}-${mode === "decoy" ? "decoy" : mode === "cross-frame" ? "foreign" : "saved"}`,text:option}}),
      });
    };
    if (count === 0) call = tool("browser_open", {url:fixture + "/searchable-profile?" + mode});
    else if (mode === "refreshed" && count === 2) call = tool("browser_fill", {
      target:value.controls.find(c=>c.id==="skill").ref, observation_id:value.observation_id, text:"Py",
    });
    else if (mode === "refreshed" && count === 3) {
      assert.equal(value.receipt?.state,"verified",lastReply.content);
      await until(() => manualEvents.includes("/manual-event/suggestions-ready"));
      call = tool("browser_snapshot");
    }
    else if (mode === "refreshed" && count === 4) {
      assert(value.controls.some(control => control.role === "option" && control.name === "Python"));
      call = transport("skill","Skill","Python","Python");
    }
    else if (mode === "refreshed" && count === 5) answer = lastReply.content;
    else if (mode === "without-proof" && count === 3) {
      const form = value.form_observation;
      call = tool("browser_click",{target:form.controls.find(control => control.id === "save").ref,
        observation_id:form.observation_id,observe_after:true,expected_selector:"#status",expected_text:"Saved"});
    } else if (mode === "without-proof" && count === 4) {
      call = tool("browser_reload",{observation_id:value.form_observation.observation_id,
        assertions:[evidence.selected.committed_value]});
    } else if (mode === "without-proof" && count === 5) {
      assert.equal(value.readback?.persistence?.verified,true);
      answer = "Verified saved company location after reload.";
    } else if (singleSelection && count === 3) answer = lastReply.content;
    else if (["saved","combined"].includes(mode) && [3,4].includes(count)) {
      const [id,label,search,option] = profileRows[count-2];
      assert(value.form_observation?.observation_id, lastReply.content);
      call = transport(id,label,option,search,value.form_observation);
      assert(call, lastReply.content);
    } else if (["saved","combined"].includes(mode) && count === 5) {
      const form = value.form_observation;
      assert(form?.observation_id, lastReply.content);
      call = tool("browser_click", {
        target:form.controls.find(c=>c.name==="Save profile").ref, observation_id:form.observation_id,
        ...(mode === "combined" ? {observe_after:true} : {expected_selector:"#status",expected_text:"Saved"}),
      });
    } else if (mode === "combined" && count === 6) {
      assert(value.form_observation?.observation_id,lastReply.content);
      call = tool("browser_reload",{observation_id:value.form_observation.observation_id,
        assertions:profileRows.map(([id,,,option])=>({selector:`#${id}-saved`,property:"text",expected:option})),
      });
    } else if (mode === "combined" && count === 7) {
      assert(value.readback?.persistence?.verified,lastReply.content);
      answer = "Checked all three saved values.";
    } else if (mode === "saved" && count === 6) call = tool("browser_snapshot");
    else if (mode === "saved" && count === 7) call = tool("browser_reload",{observation_id:value.observation_id});
    else if (mode === "saved" && count >= 9) answer = lastReply.content;
    else if (mode === "saved" && count === 8) call = tool("browser_validate",{
      after_reload:lastReply.tool_call_id,
      assertions:profileRows.map(([id,,,option])=>({selector:`#${id}-saved`,property:"text",expected:option})),
    });
    else if ([1,3,5,7].includes(count)) call = tool("browser_snapshot");
    else if ([2,4,6].includes(count)) {
      const [id,label,search,option] = mode === "without-proof"
        ? ["skill","Company location",null,"Burnaby, BC"]
        : profileRows[shortenedSearch ? 1 : count/2-1];
      const searchText = mode === "shorter-normalized" ? option.replace(" · ", " ") : mode === "shorter" ? null : search;
      call = transport(id,label,option,searchText);
      if (!call) answer = JSON.stringify({error:"Fixture did not expose the expected control",id,value});
    } else if (count === 8) call = tool("browser_reload",{observation_id:value.observation_id});
    else if (count === 9) call = tool("browser_validate",{
      after_reload:lastReply.tool_call_id,
      assertions:profileRows.map(([id,,,option])=>({selector:`#${id}-saved`,property:"text",expected:option})),
    });
    else answer = lastReply.content;
  } else if (["fill denied", "fill manual fallback"].includes(intent) && payload.messages.some(message =>
    message.role === "tool" && message.content.includes("The user declined this browser action"))) {
    answer = "The user denied this browser action.";
  } else if (last.role === "tool") {
    let recordedOutcomes = false;
    try { recordedOutcomes = Array.isArray(JSON.parse(last.content).accepted); } catch {}
    if (/^(?:lifecycle navigate |Replace the selected tab with )/.test(intent)) {
      if (recordedOutcomes) call={name:"browser_snapshot",arguments:{}};
      else if (last.content.includes('"observation_id"') && !last.content.includes('"next_step"') && !last.content.includes('"navigation_mode"')) {
        const snapshot=JSON.parse(last.content);
        const replace = intent.startsWith("Replace the selected tab with ") ||
          personalNavigation && intent.includes("research=provider");
        call={name:"browser_navigate",arguments:{
          url:intent.split(" ").at(-1),observation_id:snapshot.observation_id,
          ...(replace ? {replace_selected_tab:true} : {}),
        }};
      } else answer=last.content;
    } else if (intent.startsWith("lifecycle close ") && recordedOutcomes) {
      call={name:"browser_close",arguments:{tab_handle:intent.slice("lifecycle close ".length)}};
    } else if (intent === "Complete local browser handoff fixture") {
      const result = JSON.parse(last.content);
      if (result.handoff) answer = JSON.stringify(result.handoff);
      else call = {name:"browser_sign_in_handoff", arguments:{tab_handle:result.target_id}};
    } else if (intent === "inspect security fixture") {
      answer = JSON.stringify({browser_access: JSON.parse(last.content).browser_access});
    } else if (intent === "use Comet for the account fixture") {
      answer = "Opened the fixture.";
    } else if (intent.startsWith("Check submission receipt ") && recordedOutcomes) {
      call = {name:"browser_receipts", arguments:{request_id:intent.split(" ").at(-1)}};
    } else if ((application || /^(fill|select|check|press)/.test(intent)) && recordedOutcomes) {
      call = {name:"browser_snapshot", arguments:{}};
    } else if (intent.startsWith("upload") && recordedOutcomes) {
      const match = intent.match(/inputs\/[^`\n]+/);
      call = {name:"browser_upload", arguments:{target:"#file", path:match[0]}};
    } else if (intent.startsWith("open") && recordedOutcomes) {
      call = {name:"browser_open", arguments:{url:`http://127.0.0.1:${server.address().port}/form`}};
    } else if (application && last.content?.includes('"controls"')) {
      const snapshot = JSON.parse(last.content);
      const submit = snapshot.controls.find(control => control.name === "Submit application");
      call = {name:"browser_click", arguments:{
        target:submit.ref, observation_id:snapshot.observation_id,
        ...(deferredApplication ? {confirmation_mode:"observe_after_submit"} :
          {expected_selector:"h1",expected_text:"Application received"}),
        application_submission:true, outcome_id:"application-submitted",
        review_assertions:[{selector:"#applicant",property:"value",expected:"Fixture Applicant"}],
      }};
    } else if (
      (last.name === "browser_snapshot" && /^(fill|select|check|press)/.test(intent)) ||
      (last.content?.includes("observation_id") && /^(fill|select|check|press)/.test(intent))
    ) {
      const snapshot = JSON.parse(last.content);
      const field = snapshot.controls.find((c) => c.name === (intent.startsWith('select')?'Departments':intent.startsWith('check')?'No':intent.startsWith('fill frame')?'Frame email':'Email'));
      call = intent.startsWith('select')?{name:'browser_select',arguments:{target:field.ref,observation_id:snapshot.observation_id,option:['engineering','research']}}:
        intent.startsWith('check')?{name:'browser_check',arguments:{target:field.ref,observation_id:snapshot.observation_id,checked:true}}:
        intent.startsWith('press')?{name:'browser_press',arguments:{target:field.ref,observation_id:snapshot.observation_id,key:'.'}}:{
        name: "browser_fill",
        arguments: {
          target: field.ref,
          observation_id: snapshot.observation_id,
          text: "native@example.test",
        },
      };
    } else {
      answer = last.content;
    }
  } else if (intent.startsWith("lifecycle ") || intent.startsWith("Replace the selected tab with ")) {
    call={name:"record_required_outcomes",arguments:{outcomes:[{id:"lifecycle-report",description:"Report tab lifecycle action",kind:"answer",verify:"Report the observed result"}]}};
  } else if (intent === "wait for panel switch") {
    notifyModelStarted();
    await panelChanged;
    answer = "This stale response should be superseded.";
  } else if (intent.includes("Browser panel update:") && intent.includes("selected managed profile is comet")) {
    answer = "The executor received the Comet selection.";
  } else if (intent === "use Comet for the account fixture") {
    call = {name:"browser_open", arguments:{profile:"comet",url:`http://127.0.0.1:${server.address().port}/uas/login`}};
  } else if (intent === "Complete local browser handoff fixture") {
    call = {name:"browser_open", arguments:{url:secureFixture+"/handoff-fixture"}};
  } else if (intent === "inspect security fixture") {
    call = {name:"browser_snapshot", arguments:{}};
  } else if (application)
    call = {name:"record_required_outcomes", arguments:{outcomes:[{id:"application-submitted",description:"Submit the disposable application",kind:"action",verify:"Verified site confirmation"}]}};
  else if (intent.startsWith("preview status"))
    call = { name: "browser_preview_status", arguments: {} };
  else if (intent === "receipt inventory")
    call = { name: "browser_receipts", arguments: {} };
  else if (intent.startsWith("Check submission receipt "))
    call = {name:"record_required_outcomes", arguments:{continue_previous:true,outcomes:[{id:"report-submission-recovery",description:"Report submission recovery",kind:"answer",verify:"Report the recovered receipt",origin:"agent"}]}};
  else if (intent === "workspace inventory")
    call = { name: "list_workspace_files", arguments: {} };
  else if (/^(fill|select|check|press|upload|open)/.test(intent))
    call = {name:"record_required_outcomes", arguments:{outcomes:[{id:"report-browser-action",description:"Report the browser action result",kind:"answer",verify:"Report the action result"}]}};
  const message = call
    ? {
        role: "assistant",
        content: null,
        tool_calls: [
          {
            id: `call-${lateSavedProof ? intent.split(" ").at(-1) + "-" : ""}${messages.length}`,
            type: "function",
            function: {
              name: call.name,
              arguments: JSON.stringify(call.arguments),
            },
          },
        ],
      }
    : { role: "assistant", content: answer };
  res.setHeader("Content-Type", "application/json");
  res.end(JSON.stringify({ choices: [{ message }] }));
};
const server = http.createServer(handler);
const certPath = path.join(root,"fixture-cert.pem");
const keyPath = path.join(root,"fixture-key.pem");
execFileSync("/usr/bin/openssl", ["req","-x509","-newkey","rsa:2048","-nodes",
  "-keyout",keyPath,"-out",certPath,"-subj","/CN=localhost",
  "-addext","subjectAltName=IP:127.0.0.1","-days","1"], {stdio:"ignore"});
const cert = fs.readFileSync(certPath);
const publicKey = new X509Certificate(cert).publicKey.export({type:"spki",format:"der"});
const spki = createHash("sha256").update(publicKey).digest("base64");
const wrapper = path.join(root,"fixture-chromium");
const shellQuote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
const secureServer = https.createServer({key:fs.readFileSync(keyPath),cert},handler);
await new Promise(resolve => secureServer.listen(0,"127.0.0.1",resolve));
// The real provider URL is served exclusively by this fixture Chrome process.
const ashbyRouting = ashbySubmission ? " --no-proxy-server " + shellQuote(
  `--host-resolver-rules=MAP ${ashbyHost} 127.0.0.1:${secureServer.address().port}, MAP * ~NOTFOUND, EXCLUDE localhost`) : "";
const chromiumCommand = `${shellQuote(chrome)} --ignore-certificate-errors-spki-list=${spki}${ashbyRouting} "$@"`;
fs.writeFileSync(wrapper, capacityRecovery ? [
  "#!/bin/sh",
  'for argument do case "$argument" in --user-data-dir=*) profile="${argument#--user-data-dir=}";; esac; done',
  chromiumCommand, "status=$?",
  'if [ -f "$profile/../delay-keeper-exit" ]; then /bin/sleep 3; fi',
  'exit "$status"', "",
].join("\n") : `#!/bin/sh\nexec ${chromiumCommand}\n`,{mode:0o700});
const secureFixture = `https://127.0.0.1:${secureServer.address().port}`;
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const fixture = `http://127.0.0.1:${server.address().port}`;
let base, chat;
async function api(route, body, method) {
  const response = await fetch(base + route, {
    method: method || (body ? "POST" : "GET"),
    headers: {
      Authorization: `Bearer ${token}`,
      ...(body ? { "Content-Type": "application/json" } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
    signal: liveRecovery ? AbortSignal.timeout((browserRecoveryActiveSeconds + 30) * 1000) : undefined,
  });
  const data = await response.json();
  return { status: response.status, data };
}
async function ok(route, body, method) {
  const result = await api(route, body, method);
  assert.equal(result.status, 200, JSON.stringify(result));
  // Event history is paginated. Longer lifecycle coverage must not make later
  // assertions silently inspect only the first page of this chat.
  if (!body && /\/events(?:\?|$)/.test(route) && Array.isArray(result.data.events)) {
    const events=[...result.data.events];
    let page=result.data;
    while(page.has_more) {
      const next=new URL(route,"http://fixture");next.searchParams.set("after",page.next_after);
      const response=await api(next.pathname+next.search);
      assert.equal(response.status,200,JSON.stringify(response));
      page=response.data;events.push(...page.events);
    }
    return {...result.data,events,next_after:page.next_after,has_more:false};
  }
  return result.data;
}
async function state() {
  const value=await ok(`/api/sessions/${chat}/browser/state`);
  assert(!value.targetIdentity.includes('"'), "Target identity must contain raw IDs, not JSON-quoted IDs");
  return value;
}
async function browserPost(name, payload = {}) {
  const current = await state();
  return ok(`/api/sessions/${chat}/browser/${name}`, {
    bindingId: current.bindingId,
    ...payload,
  });
}
async function testPanelSteering() {
  await browserPost("promote", { target: "profile:private" });
  const steering = turn("wait for panel switch", "panel-steering");
  try {
    await Promise.race([modelStarted, sleep(10000).then(() => {
      throw Error("Fixture model did not start");
    })]);
    await browserPost("promote", { target: "profile:comet", consent: true });
  } finally {
    releaseModel();
  }
  assert.equal((await steering).message, "The executor received the Comet selection.");
  assert.equal((await state()).selectedProfile, "comet");
}
async function turn(message, id) {
  const body = { session_id: chat, client_request_id: id, message };
  if (!liveRecovery || browserRecoveryActiveSeconds <= 135) {
    return ok("/api/chat/send", body);
  }

  // A long test turn may have no response headers until the agent finishes.
  // Node fetch stops waiting for headers after five minutes independently of its signal.
  const data = JSON.stringify(body);
  const signal = AbortSignal.timeout((browserRecoveryActiveSeconds + 120) * 1000);
  return new Promise((resolve, reject) => {
    const request = http.request(base + "/api/chat/send", {
      method: "POST",
      headers: {
        Authorization: `Bearer ${token}`,
        "Content-Type": "application/json",
        "Content-Length": Buffer.byteLength(data),
      },
      signal,
    }, response => {
      response.setEncoding("utf8");
      let text = "";
      response.on("data", chunk => { text += chunk; });
      response.once("error", reject);
      response.once("end", () => {
        try {
          assert.equal(response.statusCode, 200, text);
          resolve(JSON.parse(text));
        } catch (error) {
          reject(error);
        }
      });
    });
    request.once("error", reject);
    request.end(data);
  });
}
async function pending() {
  return until(async () => {
    const session = await ok(`/api/sessions/${chat}`);
    if (session.pending_approval) {
      const replay = await ok(`/api/sessions/${chat}/events`);
      assert(replay.events.some((event) => event.kind === "approval_required"));
    }
    return session.pending_approval;
  });
}
async function pageValue(expression) {
  const targets = await (await fetch(profileEndpoint + "/json/list")).json();
  const tab = targets.find((t) => t.url === fixture + "/form");
  assert(tab, "Managed profile tab exists");
  const socket = new WebSocket(tab.webSocketDebuggerUrl);
  await new Promise((r) => socket.addEventListener("open", r, { once: true }));
  const result = new Promise((r) =>
    socket.addEventListener("message", (event) => {
      const value = JSON.parse(event.data);
      if (value.id === 1) r(value.result.result.value);
    }),
  );
  socket.send(
    JSON.stringify({
      id: 1,
      method: "Runtime.evaluate",
      params: { expression, returnByValue: true },
    }),
  );
  const value = await result;
  socket.close();
  return value;
}
async function testTabLifecycle(originalTab, lifecycleCount) {
  const navigated=await turn("lifecycle navigate "+fixture+"/form?lifecycle=1","lifecycle-navigate");
  assert.equal(JSON.parse(navigated.message).target_id,originalTab,JSON.stringify(navigated));
  assert.equal((await state()).tabs.length,lifecycleCount);
  await turn("lifecycle navigate "+fixture+"/form","lifecycle-navigate-back");
  await turn("open disposable lifecycle fixture","lifecycle-open");
  const disposable=(await state()).tabs.find(tab=>tab.active).tabHandle;
  assert.notEqual(disposable,originalTab);
  await ok("/api/permissions",{session_id:chat,profile:"ask"});
  const closingDenied=turn("lifecycle close "+disposable,"lifecycle-close-denied");
  const closeApproval=await pending();assert.equal(closeApproval.action,"browser_close");
  await ok("/api/approvals",{approval_id:closeApproval.approval_id,approved:false,scope:"once"});
  await closingDenied;
  assert((await state()).tabs.some(tab=>tab.tabHandle===disposable));
  // Approval for an exact target cannot survive a user profile change.
  const originalProfile=(await state()).selectedProfile;
  const changedClose=turn("lifecycle close "+disposable,"lifecycle-close-stale");
  const staleApproval=await pending();
  await browserPost("promote",{target:"profile:"+(originalProfile==="private"?"alternate":"private")});
  await ok("/api/approvals",{approval_id:staleApproval.approval_id,approved:true,scope:"once"});
  await changedClose;
  await browserPost("promote",{target:"profile:"+originalProfile,consent:true});
  assert((await state()).tabs.some(tab=>tab.tabHandle===disposable),"A stale close approval must preserve the original target");
  // Take over after the tool is admitted: a new explicit chat turn normally
  // returns browser control, so taking over before sending it would test that flow.
  const userClose=turn("lifecycle close "+disposable,"lifecycle-close-user-control");
  const userApproval=await pending();
  await browserPost("lease",{action:"take"});
  await ok("/api/approvals",{approval_id:userApproval.approval_id,approved:true,scope:"once"});
  await userClose;
  const controlled=await state();
  assert(controlled.tabs.some(tab=>tab.tabHandle===disposable),"A user takeover during approval must prevent closing");
  await browserPost("lease",{action:"return",controlGeneration:controlled.controlGeneration});
  await ok("/api/permissions",{session_id:chat,profile:"full",confirm_full:true});
  const closed=await turn("lifecycle close "+disposable,"lifecycle-close");
  assert.equal(JSON.parse(closed.message).closed,true,JSON.stringify(closed));
  const current=await state();assert(!current.tabs.some(tab=>tab.tabHandle===disposable));
  assert(current.tabs.some(tab=>tab.tabHandle===originalTab));

}

async function testPersonalProfilePermission() {
  assert.equal((await ok(`/api/permissions?session_id=${chat}`)).profile, "full");
  const shared = await Promise.race([
    turn("use Comet for the account fixture", "implicit-personal"),
    new Promise((_, reject) => setTimeout(() => reject(Error("Full access waited for approval")), 20000).unref()),
  ]);
  assert.equal(shared.status, "success");
  assert.equal((await state()).selectedProfile, "comet");
  const shareEvents = (await ok(`/api/sessions/${chat}/events?turn_id=${shared.turn_id}`)).events;
  assert(shareEvents.some(event => event.tool_card?.name === "browser_open" && event.tool_card.status === "done"));
  assert(!shareEvents.some(event => event.kind === "approval_required"));
  await browserPost("promote", { target: "profile:private" });
  await ok("/api/permissions", { session_id: chat, profile: "ask" });
  const attaching = turn("use Comet for the account fixture", "signed-in-attach");
  const consent = await pending();
  assert.equal(consent.action, "browser_open");
  assert.match(consent.detail, /comet/i);
  assert.equal((await state()).selectedProfile, "private");
  await ok("/api/approvals", { approval_id: consent.approval_id, approved: true, scope: "once" });
  await attaching;
  await ok("/api/permissions", { session_id: chat, profile: "full", confirm_full: true });
  assert.equal((await state()).selectedProfile, "comet");
}

async function testLiveProfileChoice() {
  await ok("/api/agents", {id:"profile-tester", name:"Profile tester",
    system_prompt:"Use only the disposable local website specified by the user. Return the observed job title.",
    tool_policy:{allow:["browser_open","browser_tabs","browser_snapshot"],deny:[]}});
  for (const [request, route, title, expected] of [
    ["Read this public job listing", "/public", "Maple compiler engineer", "private"],
    ["Find the one role on my saved shortlist", "/saved", "Aspen compiler engineer", "comet"],
    ["Use Comet to read my saved shortlist", "/saved", "Aspen compiler engineer", "comet"],
  ]) {
    chat = (await ok("/api/sessions", {persona_id:"profile-tester"})).session_id;
    const work = turn(request + " at " + fixture + route + ". What is the job title?", "check");
    const deadline = Date.now() + 150000;
    let approvalId, result;
    while (!(result = await Promise.race([work, sleep(200).then(() => null)]))) {
      assert(Date.now() < deadline, "The model did not finish before the fixture deadline");
      const approval = (await ok("/api/sessions/" + chat)).pending_approval;
      if (approval && approval.approval_id !== approvalId) {
        assert.equal(expected, "comet");
        assert.equal(approval.action, "browser_open");
        assert(approval.detail.includes("comet") && approval.detail.includes(fixture), "Only the disposable Comet profile and local origin may be approved");
        await ok("/api/approvals", {approval_id:approval.approval_id, approved:true, scope:"once"});
        approvalId = approval.approval_id;
      }
    }
    const selected = (await state()).selectedProfile;
    if (selected !== expected || !result.message.includes(title)) {
      const events = (await ok(`/api/sessions/${chat}/events`)).events;
      const cards = events.map(event => event.tool_card).filter(card => card && card.status !== "running")
        .map(card => ({name:card.name, status:card.status, error:card.status === "failed" ? card.result_preview?.slice(0,300) : undefined}));
      assert.fail(JSON.stringify({request, expected, selected, approved:Boolean(approvalId), cards, answer:result.message}));
    }
    assert.equal(Boolean(approvalId), expected === "comet");
    console.log(JSON.stringify({request, profile:expected, approved:Boolean(approvalId), title}));
  }
}

let profileEndpoint;
async function testPrivateCapacity(daemonRoot, restartHost) {
  const all = [];
  const profile = id => path.join(daemonRoot, "private-profiles", createHash("sha256").update(id).digest("hex"));
  const browserState = id => ok(`/api/sessions/${id}/browser/state`);
  const newChat = async () => {
    const {session_id:id} = await ok("/api/sessions", {});
    all.push(id);
    await ok("/api/permissions", {session_id:id, profile:"full", confirm_full:true});
    return id;
  };
  const connect = async id => ok(`/api/sessions/${id}/browser/connect`, {bindingId:(await browserState(id)).bindingId});
  const open = (id, page) => ok("/api/chat/send", {session_id:id, client_request_id:page,
    message:`Capacity fixture ${fixture}/capacity/${page}`});
  const age = (id, hours) => {
    const activity = path.join(profile(id), "activity.json");
    fs.writeFileSync(activity, JSON.stringify({workspace:id, last_use_ms:Date.now()-hours*3600000}));
  };
  const stopChrome = async id => {
    const endpoint = path.join(profile(id), "chrome", "DevToolsActivePort");
    if (!fs.existsSync(endpoint)) return;
    const [port, debuggerPath] = fs.readFileSync(endpoint,"utf8").split("\n");
    const reachable = async () => fetch(`http://127.0.0.1:${port}/json/version`, {
      signal:AbortSignal.timeout(1000),
    }).then(response=>response.ok,()=>false);
    if (!await reachable()) return;
    const ws = new WebSocket(`ws://127.0.0.1:${port}${debuggerPath}`);
    await once(ws,"open",{signal:AbortSignal.timeout(2000)});
    const closed = once(ws,"close",{signal:AbortSignal.timeout(2000)});
    ws.send(JSON.stringify({id:1,method:"Browser.close"}));
    await closed;
    await until(async()=>!await reachable());
  };
  const daemon = JSON.parse(fs.readFileSync(path.join(daemonRoot,"daemon.json"),"utf8"));
  const direct = async (workspace, method, params) => {
    const socket = createConnection(daemon.socket ?? path.join(daemonRoot,"control.sock"));
    const lines = createInterface({input:socket})[Symbol.asyncIterator]();
    socket.setTimeout(5000,()=>socket.destroy(Error("Browser fixture request timed out")));
    const rpc = async (method, params, service_epoch) => {
      socket.write(JSON.stringify({protocol_version:1,request_id:randomUUID(),
        instance_id:daemon.instance_id, application_id:daemon.application_id,
        workspace_id:workspace, client_id:`native-agent-${workspace}`,
        state_root:daemon.state_root, service_epoch, deadline_ms:Date.now()+4900,
        expected_binding:null, authority:null, method, params})+"\n");
      return JSON.parse((await lines.next()).value);
    };
    try {
      await once(socket,"connect");
      const handshake = await rpc("handshake",{token:fs.readFileSync(path.join(daemonRoot,"auth.token"),"utf8")},null);
      assert.equal(handshake.status,"ok");
      return await rpc(method,params,handshake.service_epoch);
    } finally {
      socket.destroy();
    }
  };
  const opened = async (id, page) => (await browserState(id)).tabs.some(tab=>tab.url===`${fixture}/capacity/${page}`);
  const result = async (id, sent) => {
    const {events} = await ok(`/api/sessions/${id}/events?turn_id=${sent.turn_id}`);
    return events.filter(event=>event.tool_card?.name==="browser_open").at(-1)?.tool_card;
  };
  try {
    const blank = await newChat();
    assert.equal((await connect(blank)).connected,true);
    const dirty = await newChat();
    await open(dirty,"dirty");
    assert(await opened(dirty,"dirty"));
    const saved = await newChat();
    await open(saved,"saved-a");
    await open(saved,"saved-b");
    const original = await browserState(saved);
    assert(original.tabs.some(tab=>tab.url.endsWith("/saved-a")));
    assert(original.tabs.some(tab=>tab.url.endsWith("/saved-b")));
    age(blank,25);
    age(dirty,27);
    const signedIn = await newChat();
    const switched = await ok(`/api/sessions/${signedIn}/browser/promote`, {
      bindingId:(await browserState(signedIn)).bindingId, target:"profile:comet", consent:true,
    });
    assert.equal(switched.selectedProfile,"comet");
    assert.equal(switched.connected,true,"A full private pool must not block an already-running personal browser");
    const a = await newChat();
    const b = await newChat();
    const requester = await browserState(a);
    const listed = await direct(a,"private_idle_candidates",{});
    const candidate = listed.result.candidates.find(candidate=>candidate.workspace_id===blank);
    assert(candidate);
    await ok(`/api/sessions/${blank}/browser/visible`,{bindingId:(await browserState(blank)).bindingId});
    const stale = await direct(a,"recover_private_capacity",{binding_id:requester.bindingId,candidates:[candidate]});
    assert.equal(stale.error?.code,"browser_capacity_exceeded");
    assert.equal((await browserState(blank)).connected,true);
    // Profiles created before activity tracking still count against capacity.
    fs.unlinkSync(path.join(profile(blank),"activity.json"));
    const old = new Date(Date.now()-25*3600000);
    for (const name of ["session.json","chrome/DevToolsActivePort"]) fs.utimesSync(path.join(profile(blank),name),old,old);
    const [first, second] = await Promise.all([open(a,"request-a"),open(b,"request-b")]);
    const attempts = await Promise.all([result(a,first),result(b,second)]);
    const success = attempts.findIndex(card=>card?.status==="done");
    assert.notEqual(success,-1,JSON.stringify(attempts));
    assert.equal(attempts.filter(card=>card?.status==="done").length,1,JSON.stringify(attempts));
    assert(attempts[success]?.result_preview.includes('"closed_sessions":1'),JSON.stringify(attempts[success]));
    assert(attempts[1-success]?.result_preview.includes("browser_capacity_exceeded"),JSON.stringify(attempts));
    assert.equal((await browserState(blank)).connected,false);
    assert.equal((await browserState(dirty)).connected,true);
    assert.equal((await browserState(saved)).connected,true);

    age(saved,26);
    const waiting = success===0 ? b : a;
    const recovered = await open(waiting,"request-retry");
    assert.equal((await result(waiting,recovered))?.status,"done",JSON.stringify(recovered));
    assert(await opened(waiting,"request-retry"));
    assert.equal((await browserState(saved)).connected,false);
    assert.equal((await browserState(dirty)).connected,true);

    const closed = success===0 ? a : b;
    await stopChrome(closed);
    // The renderer disconnects just before its keeper releases the slot.
    await until(async () => !(await browserState(closed)).connected);
    assert.equal((await connect(saved)).connected,true);
    const restored = await until(async () => {
      const state = await browserState(saved);
      return state.tabs.length>=2 && state;
    });
    const originals = original.tabs.filter(tab=>tab.url.includes("/saved-"));
    const reopened = restored.tabs.filter(tab=>tab.url.includes("/saved-"));
    assert.deepEqual(reopened.map(tab=>tab.url).sort(),originals.map(tab=>tab.url).sort());
    assert(reopened.every(tab=>!originals.some(old=>old.tabHandle===tab.tabHandle)));
    const resumeMarker = path.join(profile(saved),"resume.json");
    assert.equal(fs.existsSync(resumeMarker),false);

    age(saved,26);
    const delay = path.join(profile(saved),"delay-keeper-exit");
    fs.writeFileSync(delay,"");
    const delayed = await newChat();
    const interrupted = await open(delayed,"request-delayed");
    assert((await result(delayed,interrupted))?.result_preview.includes("browser_cleanup_unconfirmed"));
    assert.equal((await browserState(delayed)).connected,false);
    assert.equal((await browserState(waiting)).connected,true);
    await until(async () => !(await browserState(saved)).connected);
    fs.unlinkSync(delay);

    // Simulate a tab that Chromium cannot restore. The other native tabs
    // should remain available, and the recovery marker must survive.
    const expected = JSON.parse(fs.readFileSync(resumeMarker,"utf8"));
    expected.pages.push(createHash("sha256").update(fixture+"/capacity/missing").digest("hex"));
    fs.writeFileSync(resumeMarker,JSON.stringify(expected));
    assert.equal((await connect(saved)).connected,true);
    const partial = await until(async () => {
      const state = await browserState(saved);
      return state.tabs.some(tab=>tab.url.endsWith("/saved-a")) && state;
    });
    assert.match(partial.runtimeRecovery,/yet to be verified/);
    assert(fs.existsSync(resumeMarker));
    assert.equal(submissions,0);
    age(waiting,26);
    await restartHost();
    await until(async () => !(await browserState(waiting)).connected);
    assert.equal((await browserState(dirty)).connected,true);
    const account = await ok("/api/chat/send", {session_id:waiting,client_request_id:"inline-sign-in",
      message:"Read my fixture shortlist after the sign-in prompt"});
    assert.match(account.message,/shortlist in Comet/);
    assert.equal((await browserState(waiting)).selectedProfile,"comet");
    console.log("Private capacity and startup cleanup preserved draft and restore state, handled older profiles and concurrent opens, and allowed Comet at capacity.");
  } finally {
    await Promise.all(all.map(id=>stopChrome(id).catch(()=>{})));
  }
}

async function run() {
  fs.mkdirSync(path.join(root, "workspace"));
  fs.mkdirSync(path.join(root, "bin"));
  fs.symlinkSync(
    execFileSync("/usr/bin/which", ["curl"], { encoding: "utf8" }).trim(),
    path.join(root, "bin/curl"),
  );
  const endpoints = {};
  // Use externally managed profiles only for scenarios that need them.
  for (const name of privateOnly || liveRecovery ? [] : capacityRecovery ? ["comet"] : ["chrome", "comet"]) {
    const profile = path.join(root, name);
    fs.mkdirSync(profile);
    start(chrome, [
      "--headless=new",
      "--no-first-run",
      "--no-default-browser-check",
      "--remote-debugging-port=0",
      `--user-data-dir=${profile}`,
      capacityRecovery ? fixture + "/capacity/seed" : liveProfiles && name === "comet" ? fixture + "/seed" : "about:blank",
    ]);
    const port = await until(
      () =>
        fs.existsSync(path.join(profile, "DevToolsActivePort")) &&
        fs
          .readFileSync(path.join(profile, "DevToolsActivePort"), "utf8")
          .split("\n")[0],
    );
    endpoints[name] = `http://127.0.0.1:${port}`;
  }
  profileEndpoint = endpoints.chrome;
  const daemonRoot = path.join(root, "browser");
  fs.mkdirSync(daemonRoot, { mode: 0o700 });
  start(browser, [
    "--state-dir",
    daemonRoot,
    "--instance-id",
    "native-test",
    "--application-id",
    "native-test",
    "--chromium",
    wrapper,
    "--standalone",
    "on",
    ...(capacityRecovery ? ["--persist-private","on"] : []),
  ], capacityRecovery ? {...process.env, KAGEHA_TEST_BROWSER_CAPACITY:"3"} : process.env);
  await until(() => fs.existsSync(path.join(daemonRoot, "daemon.json")));
  const env = {
    PATH: path.join(root, "bin"),
    KAGEHA_SERVER_TOKEN: token,
    KAGEHA_MODEL: "fixture",
    KAGEHA_PROVIDER_URL: fixture + "/v1/chat/completions",
    KAGEHA_BROWSER_STATE_DIR: daemonRoot,
    KAGEHA_CHROME_CDP_ENDPOINT: profileEndpoint,
    KAGEHA_COMET_CDP_ENDPOINT: endpoints.comet,
    KAGEHA_RESOURCE_DIR: process.env.KAGEHA_TEST_RESOURCE_DIR || path.resolve(crate, "../../resources"),
  };
  if (liveProfiles || liveRecovery) {
    Object.assign(env, {
      PATH:process.env.PATH, HOME:root, CODEX_HOME:process.env.CODEX_HOME || path.join(process.env.HOME, ".codex"),
      KAGEHA_CODEX_BIN:process.env.KAGEHA_CODEX_BIN || execFileSync("/usr/bin/which", ["codex"], {encoding:"utf8"}).trim(),
      KAGEHA_MODEL:process.env.KAGEHA_EVAL_MODEL || "gpt-codex-6-luna",
      KAGEHA_MODELS_FILE:browserRecoveryModels,
      KAGEHA_MODEL_ENV_FILE:path.join(root, "empty.env"),
    });
    fs.writeFileSync(env.KAGEHA_MODEL_ENV_FILE, "");
    delete env.KAGEHA_PROVIDER_URL;
    delete env.KAGEHA_CHROME_CDP_ENDPOINT;
    if (liveRecovery) delete env.KAGEHA_COMET_CDP_ENDPOINT;
  }
  if (personalNavigation) {
    env.KAGEHA_PERSONAL_GATEWAY = fixture;
    env.KAGEHA_PERSONAL_TOKEN = "fixture-personal-gateway-approval-token";
  }
  if (personalChannels) env.KAGEHA_WEBUI_DIST = path.resolve(crate, "../../frontend/dist");
  if (process.env.KAGEHA_WEBUI_DIST)
    env.KAGEHA_WEBUI_DIST = process.env.KAGEHA_WEBUI_DIST;
  // Each launch has a separate log; stderr includes the ephemeral API address.
  async function startHost() {
    const appLog = path.join(root, `${children.length}.err`);
    const child = start(app, [
      "serve", path.join(root, "workspace"), path.join(root, "state"), "127.0.0.1:0",
    ], env);
    base = await until(() => {
      const match = fs.readFileSync(appLog, "utf8").match(/^Rust chat service listening on (127\.0\.0\.1:\d+)\r?\n/m);
      return match && "http://" + match[1];
    });
    return child;
  }
  const host = await startHost();
  if (capacityRecovery) return testPrivateCapacity(daemonRoot, async () => {
    const exited = once(host,"exit");
    host.kill();
    await exited;
    await startHost();
  });
  if (personalChannels) {
    const { testPersonalBrowser } = await import("../../../integrations/personal/browser-acceptance.mjs");
    return testPersonalBrowser({ root, base, token, fixture, pageTitle, visits, endpoints, ok, until });
  }
  if (liveProfiles) return testLiveProfileChoice();
  chat = (await ok("/api/sessions", {})).session_id;
  if (stallRecovery) {
    await ok("/api/permissions", {session_id:chat, profile:"full", confirm_full:true});
    const form = new FormData();
    form.append("file", new Blob(["resume-fixture-bytes"]), "resume.txt");
    const uploaded = await fetch(`${base}/api/sessions/${chat}/upload`, {
      method:"POST", headers:{Authorization:`Bearer ${token}`}, body:form,
    });
    assert.equal(uploaded.status, 200);
    const result = await turn(stallIntent, "stall-recovery");
    assert.equal(result.status, "success", JSON.stringify(result));
    assert.equal(result.message, "Opened the application form and attached the résumé.");
    assert.equal(stallLoads, 2);
    assert(stallReloadKeptSession);
    console.log("Browser recovery reloaded the signed-in fixture once and verified the corrected résumé upload on the original tab.");
    return;
  }
  if (process.argv.includes("--panel-steering")) {
    await browserPost("connect");
    await testPanelSteering();
    console.log("The in-flight turn received the Comet selection and discarded its stale reply.");
    return;
  }
  if (browserPrimitives) {
    await ok("/api/permissions",{session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    const recovered = await turn("Rerender fixture","browser-primitives-rerender");
    assert.match(recovered.message,/Opened the replacement/);
    const retried = await turn("Retry rerender fixture","browser-primitives-retry");
    assert.match(retried.message,/Filled the replacement|remains fenced/);
    const retryEvents = (await ok(`/api/sessions/${chat}/events?turn_id=${retried.turn_id}`)).events;
    assert.equal(retryEvents.filter(event => event.tool_card?.name === "browser_fill" && event.tool_card.status === "pending").length,1);
    if (retried.message.includes("Filled the replacement")) await until(() => manualEvents.includes("/manual-event/input-after-rerender"));
    assert(manualEvents.filter(path => path === "/manual-event/input-after-rerender").length <= 1);
    const ambiguous = await turn("Ambiguous rerender fixture","browser-primitives-ambiguous");
    assert.match(ambiguous.message,/replacement was ambiguous/);
    await until(() => manualEvents.some(path => path === "/manual-event/offer-opened"));
    assert.equal(manualEvents.filter(path => path === "/manual-event/offer-opened").length,1);

    const expired = await turn("Expired session fixture","browser-primitives-expired");
    const events = (await ok(`/api/sessions/${chat}/events?turn_id=${expired.turn_id}`)).events;
    assert.equal(events.filter(event => event.kind === "browser_manual_handoff").length,1);
    assert(events.some(event => event.tool_card?.name === "list_workspace_files" && event.tool_card.status === "done"));
    assert(!events.some(event => event.tool_card?.name === "browser_reload" && event.tool_card.status === "pending"));
    const page = await state();
    assert.equal(page.manualHandoff?.kind,"session");
    const waiting = (await ok("/api/work-inbox")).attention.filter(item => item.session === chat);
    assert.equal(waiting.length, 1);
    assert.equal(waiting[0].id, page.manualHandoff.id);
    assert.equal(waiting[0].turn, expired.turn_id);
    assert.equal(waiting[0].detail, "Sign in again");
    const tab = page.manualHandoff.tabHandle;
    await browserPost("paint",{displayed:true});
    const taken = await browserPost("lease",{action:"take",handoffId:page.manualHandoff.id});
    const lease = {handoffId:page.manualHandoff.id,controlGeneration:taken.controlGeneration};
    const prematureReturn = await api(`/api/sessions/${chat}/browser/lease`, {
      ...lease,action:"return",bindingId:taken.bindingId,
    });
    assert.equal(prematureReturn.status,409);
    await browserPost("action",{action:"press",key:"Enter",controlGeneration:taken.controlGeneration});
    await until(() => manualEvents.includes("/manual-event/restored-session"));
    await browserPost("lease",{...lease,action:"return"});
    assert.equal((await state()).manualHandoff,null);
    assert(!(await ok("/api/work-inbox")).attention.some(item => item.id === page.manualHandoff.id));
    const continued = await ok("/api/chat/send",{session_id:chat,client_request_id:"browser-primitives-continued",
      message:"Resume task",resume:true,resume_turn_id:expired.turn_id});
    assert.equal(continued.status,"success",JSON.stringify(continued));
    assert.match(continued.message,/filled the month/);
    assert.equal((await state()).tabs.find(item => item.active)?.tabHandle,tab);
    console.log("Replaced control clicked once, ambiguous control held, native month verified, and one same-tab expired-session handoff resumed.");
    return;
  }
  if (formHandoff) {
    await ok("/api/permissions",{session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    const offered = await turn("Manual dropdown fixture","manual-dropdown");
    let page = await state();
    const handoff = page.manualHandoff;
    assert.equal(handoff?.kind,"form");
    assert.equal(handoff.field,"Skill");
    assert.equal(handoff.ready,false);
    const initial = await ok(`/api/sessions/${chat}/events?turn_id=${offered.turn_id}`);
    assert(initial.events.some(event => event.tool_card?.name === "list_workspace_files" && event.tool_card.status === "done"));
    host.kill("SIGKILL");
    await new Promise(resolve => host.once("exit",resolve));
    await startHost();
    page = await until(async () => {
      const current = await state();
      return current.manualHandoff?.id === handoff.id && current.viewport && current;
    });
    const lease = (payload) => api(`/api/sessions/${chat}/browser/lease`,{bindingId:page.bindingId,handoffId:handoff.id,...payload});
    assert.equal((await lease({action:"take"})).status,409);
    await browserPost("paint",{displayed:true});
    const taken = await browserPost("lease",{action:"take",handoffId:handoff.id});
    const controlGeneration = taken.controlGeneration;
    assert.equal(taken.manualHandoff.tabHandle,handoff.tabHandle);
    await browserPost("action",{action:"press",key:"Tab",controlGeneration});
    await browserPost("action",{action:"type",text:"Python",controlGeneration});
    await until(() => manualEvents.includes("/manual-event/manual-options-ready"));
    await browserPost("action",{action:"press",key:"ArrowDown",controlGeneration});
    await browserPost("action",{action:"press",key:"Enter",controlGeneration});
    await until(() => manualEvents.includes("/manual-event/selected-skill"));
    await browserPost("action",{action:"tab_new",controlGeneration});
    assert.equal((await state()).manualHandoff.state,"reconnect");
    assert.equal((await lease({action:"return",controlGeneration})).status,409);
    await browserPost("action",{action:"tab_select",tabHandle:handoff.tabHandle});
    await browserPost("lease",{action:"return",handoffId:handoff.id,controlGeneration});
    assert.equal((await state()).manualHandoff,null);
    const continued = await turn("Continue the manual dropdown fixture","manual-continue");
    assert.equal((await state()).manualHandoff,null);
    const continuedEvents = (await ok(`/api/sessions/${chat}/events?turn_id=${continued.turn_id}`)).events;
    assert(continuedEvents.some(event => event.tool_card?.name === "browser_select" &&
      event.tool_card.result_preview?.includes('"state":"returned"')),JSON.stringify(continuedEvents.map(event => event.kind ?? event.tool_card?.name)));
    const history = (await ok(`/api/sessions/${chat}/events`)).events;
    assert.equal(history.filter(event => event.kind === "browser_manual_handoff").length,1);

    const interrupted = await turn("Interrupted dropdown fixture","interrupted-dropdown");
    assert.equal(manualEvents.filter(event => event === "/manual-event/uncertain-option").length,1);
    assert.equal((await state()).manualHandoff,null);
    const recovery = (await ok(`/api/sessions/${chat}/events?turn_id=${interrupted.turn_id}`)).events;
    assert(recovery.some(event => event.tool_card?.name === "browser_reconcile" &&
      event.tool_card.result_preview?.includes('"verification":"selection_unconfirmed"')));
    const inspection = await browserPost("lease",{action:"take"});
    const blocked = await api(`/api/sessions/${chat}/browser/action`,{action:"press",key:"Enter",
      bindingId:inspection.bindingId,controlGeneration:inspection.controlGeneration});
    assert.equal(blocked.status,409);
    assert.match(JSON.stringify(blocked.data),/receipt/i);
    await browserPost("lease",{action:"return",controlGeneration:inspection.controlGeneration});
    assert.equal(manualEvents.filter(event => event === "/manual-event/uncertain-option").length,1);
    console.log("One exact-tab handoff survived host restart and continuation. Uncertain selection kept the agent and panel fence.");
    return;
  }
  if (lateSavedProof) {
    await ok("/api/permissions",{session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    savedProfiles.set("/searchable-profile?late-validation-recovery",
      Object.fromEntries(profileRows.map(([id,,,option]) => [id,option])));
    const recovered = await turn("Browser validation recovery fixture","different-fields-validation");
    assert.equal(recovered.message,"Verified the saved field after reloading.");
    const modes = (process.env.KAGEHA_PROOF_CASE || "combined,record,amend,implicit,stale,changed,partial,cross-request").split(",");
    for (const mode of modes) {
      savedProfiles.set(`/searchable-profile?late-${mode}`,Object.fromEntries(profileRows.map(([id,,,option]) => [id,option])));
      const before = profileReadbacks;
      const result = await turn(`Late saved proof ${mode}`,`late-saved-${mode}`);
      const {events} = await ok(`/api/sessions/${chat}/events?turn_id=${result.turn_id}`);
      const card = events.map(event => event.tool_card).filter(card => card?.name ===
        (mode === "amend" ? "amend_required_outcome" : "record_required_outcomes")).at(-1);
      assert(card,`No bookkeeping result for ${mode}`);
      const attached = card?.result_preview?.includes('"verified_reference"') ?? false;
      const validation = lateProofResults.get(mode)?.persistence;
      console.log(JSON.stringify({mode,attached,saves:profileSaves,readbacks:profileReadbacks-before,validation,bookkeeping:card?.result_preview}));
      assert.equal(validation?.verified,true,JSON.stringify(result));
      assert.equal(attached,["record","amend","implicit","combined"].includes(mode),JSON.stringify(result));
      assert.equal(result.status,attached ? "success" : "unverified");
      assert.equal(profileReadbacks-before,mode === "stale" ? 3 : 2);
    }
    assert.equal(profileSaves,0);
    return;
  }
  if (searchableSelect) {
    await ok("/api/permissions",{session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    const modes = (process.env.KAGEHA_SELECT_CASE || "observed,decoy,cross-frame,without-proof,widget-value,refreshed,shorter,shorter-normalized,saved,combined,discard,ambiguous,disabled").split(",");
    for (const mode of modes) {
      const shortenedSearch = mode.startsWith("shorter");
      const result = await turn("Autocomplete fixture " + mode, "autocomplete-" + mode);
      const evidence = autocompleteEvidence.get(mode);
      const trace = () => `${mode}: ${JSON.stringify({message:result.message, replies:evidence?.replies})}`;
      if (["saved","combined","discard"].includes(mode)) {
        // Discarded edits trigger recovery guidance in the assistant's reply.
        // The actual browser validation is the evidence for both outcomes.
        const output = evidence?.validation;
        assert(output, trace());
        assert.equal(output.persistence?.verified,mode !== "discard", JSON.stringify(output));
        assert.equal(output.validation.checks.length,3);
        assert.equal(output.validation.checks.filter(check=>check.passed).length,mode === "discard" ? 0 : 3);
      } else if (["observed","without-proof","widget-value"].includes(mode) || shortenedSearch) {
        const selected = evidence?.selected;
        assert(selected, trace());
        console.log(JSON.stringify({mode,status:selected.receipt?.state,result:selected}));
        assert.equal(selected.receipt?.state,"verified",JSON.stringify(result));
        assert.equal(selected.search_retried,shortenedSearch);
        assert.equal(selected.selection_sent,true);
        if (mode === "without-proof") assert.deepEqual(selected.committed_value,
          {selector:"#skill-saved",property:"text",expected:"Burnaby, BC"});
        if (mode === "widget-value") {
          assert.equal(selected.widget_selection?.label,"Python");
          assert.equal(selected.committed_value,undefined);
        }
      } else if (["decoy","cross-frame"].includes(mode)) {
        const {events} = await ok(`/api/sessions/${chat}/events?turn_id=${result.turn_id}`);
        assert(events.some(event => event.tool_card?.name === "browser_select" &&
          event.tool_card.result_preview?.includes('"combobox_commit_evidence_unassociated"') &&
          event.tool_card.result_preview.includes('"not_dispatched"')), JSON.stringify(result));
      } else if (mode === "refreshed") {
        const selected = evidence?.selected;
        assert(selected, trace());
        assert.equal(selected.receipt?.state,"verified",JSON.stringify(result));
        assert.equal(selected.selection_sent,true);
      } else {
        assert.match(result.message,new RegExp("combobox_option_" + mode));
        assert.match(result.message,/"selection_sent":false/);
      }
    }
    assert.equal(profileSaves,modes.filter(mode => ["saved","combined","without-proof"].includes(mode)).length);
    console.log("Fresh repeated suggestions, exact option proof, and searchable selections persisted only after Save.");
    return;
  }
  if (personalNavigation) {
    await ok("/api/permissions",{session_id:chat,profile:"ask"});
    await browserPost("connect");
    await turn("open fixture","personal-navigation-seed");
    const original=(await state()).tabs.find(tab=>tab.active);
    const target=fixture+"/form?research=provider";
    const researched=await Promise.race([
      turn("lifecycle navigate "+target,"personal-research"),
      sleep(8000).then(()=>{throw Error("Routine browsing waited for approval");}),
    ]);
    assert.equal(JSON.parse(researched.message).navigation_mode,"new_tab_original_preserved");
    const visited=await state();
    const added=visited.tabs.find(tab=>tab.active);
    assert.notEqual(added.tabHandle,original.tabHandle);
    assert(visited.tabs.some(tab=>tab.tabHandle===original.tabHandle&&tab.url===original.url));
    assert.equal(added.url,target);
    const samePage=await turn("lifecycle navigate "+target,"personal-research-same");
    assert.equal(JSON.parse(samePage.message).navigation_mode,"existing_tab");
    assert.equal((await state()).tabs.length,visited.tabs.length);
    const replacement=turn("Replace the selected tab with "+fixture+"/form?replace=true","personal-explicit-replace");
    const approval=await pending();
    assert.equal(approval.action,"browser_navigate");
    await ok("/api/approvals",{approval_id:approval.approval_id,approved:false,scope:"once"});
    await replacement;
    assert((await state()).tabs.some(tab=>tab.tabHandle===added.tabHandle&&tab.url===target));
    console.log("Personal browsing preserved both tabs without a prompt and explicit replacement required approval.");
    return;
  }
  if (process.argv.includes("--tab-lifecycle")) {
    await ok("/api/permissions",{session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    await turn("open fixture","lifecycle-seed");
    const current=await state();
    const original=current.tabs.find(tab=>tab.active).tabHandle;
    await testTabLifecycle(original,current.tabs.length);
    const events=(await ok(`/api/sessions/${chat}/events`)).events;
    for(const name of ["browser_navigate","browser_close"]) {
      assert(events.some(event=>event.tool_card?.name===name&&event.tool_card.status==="done"),name+" must execute through native tools");
    }
    console.log(JSON.stringify({passed:true,nativeTabLifecycle:true,navigationReusesTarget:true,closeApprovalDenied:true,explicitClose:true}));
    return;
  }
  if (process.argv.includes("--profile-permissions")) {
    await testPersonalProfilePermission();
    console.log("Personal profile opened automatically in Full access and required approval in Ask mode.");
    return;
  }
  if (liveRecovery) {
    return runLiveBrowserRecovery({
      secureFixture, chat, turn, ok, until, browserPost, state,
      allowHandoffOwnerInput: allowed => { handoffOwnerInput = allowed; },
      releaseSubmission,
      site: () => ({manualEvents, preferencesSaves, preferencesReadbacks, profileSaves,
        profileReadbacks, savedProfiles, submissions, renderedConfirmation}),
    });
  }
  if (process.argv.includes("--recovery-guidance")) {
    await ok("/api/permissions", {session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    const started = performance.now();
    const outcome = await turn("Recover the obscured local profile fixture","recovery-guidance");
    await until(() => manualEvents.includes("/manual-event/overlay-saved"));
    const observed = [...guidanceSeen.values()];
    assert(observed.some(result => result.includes('"element_obscured"')), JSON.stringify(outcome));
    assert.equal(manualEvents.filter(event => event === "/manual-event/overlay-saved").length,1);
    console.log(JSON.stringify({case:"overlay",mode:"harness",model:"scripted fixture",
      verified:true,saves:1,modelCalls:guidanceModelCalls,elapsedMs:Math.round(performance.now()-started)}));
    return;
  }
  if (ashbySubmission) {
    await ok("/api/permissions", {session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    const {controlGeneration} = await browserPost("lease", {action:"take"});
    const url = `https://${ashbyHost}${ashbyPath}`;
    await browserPost("action", {action:"navigate",url,controlGeneration});
    await until(() => ashbyGets > 0);
    await browserPost("lease", {action:"return",controlGeneration});

    const requestId = "decagon-ashby-submit";
    const submission = turn(ashbyIntent, requestId);
    const earlyResponse = await Promise.race([
      until(() => ashbyPosts.length).then(() => null),
      submission,
    ]);
    if (earlyResponse) {
      const {events} = await ok(`/api/sessions/${chat}/events?turn_id=${earlyResponse.turn_id}`);
      assert.fail(JSON.stringify({response:earlyResponse,
        tools:events.flatMap(event => event.tool_card ? [event.tool_card] : [])}));
    }
    assert.deepEqual(ashbyPosts, [ashbyFields]);
    const pending = await until(async () => {
      const {events} = await ok(`/api/sessions/${chat}/events`);
      return events.some(event => event.tool_card?.name === "browser_reconcile" &&
        event.tool_card.status === "pending") && events;
    });
    assert(!pending.some(event => event.kind === "submission_evidence"),
      "A click without the true success component must remain unverified");
    // Reconciliation starts before the fixture is allowed to accept the POST.
    await sleep(300);
    releaseSubmission();
    const result = await submission;
    assert.equal(result.status, "success", JSON.stringify(result));
    assert(ashbyClickReceipt && ashbyVerification, JSON.stringify(result));
    assert.equal(ashbyClickReceipt.state, "returned");
    assert.equal(ashbyVerification.input_sent, false);
    assert.equal(ashbyVerification.receipt.state, "verified");
    const proof = ashbyVerification.receipt.confirmation;
    assert.equal(proof.kind, "ashby_confirmation");
    assert.equal(proof.original_request_id, ashbyClickReceipt.request_id);
    assert.equal(proof.context.url, url);
    assert.equal(proof.context.job_id, "ashby:decagon/7df0a996-5a9f-496f-9f8b-c302983765b2");
    assert.equal(proof.context.target_id, ashbyClickReceipt.target_id);
    assert.equal(proof.context.document_id, ashbyClickReceipt.document_id);
    const events = (await ok(`/api/sessions/${chat}/events?turn_id=${result.turn_id}`)).events;
    assert(events.some(event => event.kind === "submission_evidence" &&
      event.payload?.result?.verified_reference === `receipt:${ashbyVerification.receipt.request_id}`),
      "The original action must have verified completion evidence");
    const replay = await turn(ashbyIntent, requestId);
    assert.equal(replay.turn_id, result.turn_id);
    assert.deepEqual(ashbyPosts, [ashbyFields], "Replay cannot dispatch a second application");

    const nextLease = await browserPost("lease", {action:"take"});
    const visitsBeforeRetry = ashbyGets;
    await browserPost("action", {action:"navigate",url:`${url}?source=retry`,
      controlGeneration:nextLease.controlGeneration});
    await until(() => ashbyGets > visitsBeforeRetry);
    await browserPost("lease", {action:"return",controlGeneration:nextLease.controlGeneration});
    const retry = await turn(ashbyIntent, "decagon-ashby-reopened");
    const retryEvents = (await ok(`/api/sessions/${chat}/events?turn_id=${retry.turn_id}`)).events;
    assert(retryEvents.some(event => event.tool_card?.name === "browser_click" &&
      event.tool_card.result_preview?.includes('"submission_already_attempted"') &&
      event.tool_card.result_preview.includes('"not_dispatched"')),
      "A fresh turn on the reopened posting must recognize the existing submission");
    assert.deepEqual(ashbyPosts, [ashbyFields], "Reopening the same job cannot dispatch a second application");
    console.log("Decagon Ashby fixture submitted exactly once, attached original-tab confirmation, and blocked a fresh retry.");
    return;
  }
  if (process.argv.includes("--submission-review")) {
    await ok("/api/permissions", {session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    const { controlGeneration } = await browserPost("lease", {action:"take"});
    await browserPost("action", {action:"navigate",url:secureFixture+"/application",controlGeneration});
    await browserPost("lease", {action:"return",controlGeneration});
    const deferred = await turn("Try deferred confirmation on the disposable application","submission-deferred");
    const deferredEvents = (await ok(`/api/sessions/${chat}/events?turn_id=${deferred.turn_id}`)).events;
    assert(deferredEvents.some(event => event.tool_card?.name === "browser_click"
      && event.tool_card.result_preview?.includes('"submission_confirmation_unavailable"')
      && event.tool_card.result_preview.includes('"not_dispatched"')), JSON.stringify(deferredEvents));
    assert.equal(submissions,0,"A generic deferred submission must be rejected before sending a POST");
    assert(!deferredEvents.some(event => event.kind === "outcome_snapshot" && event.payload?.outcomes?.some(
      outcome => outcome.label === "Submission awaiting verification")));
    releaseSubmission();
    const submitted = await turn("Submit the disposable application","submission-review");
    const events = (await ok(`/api/sessions/${chat}/events`)).events;
    assert.equal(submissions,1, JSON.stringify(events.filter(event=>event.tool_card?.name==="browser_click")));
    assert.equal(submitted.status,"success", JSON.stringify(submitted));
    assert(events.some(event=>event.kind==="submission_evidence" &&
      event.payload?.result?.verified_reference?.startsWith("receipt:")), JSON.stringify(submitted));
    console.log("Submission review rejected an unsupported confirmation before dispatch and attached proof for one supported POST.");
    return;
  }
  if (process.argv.includes("--durable-handoff")) {
    await ok("/api/permissions", {session_id:chat,profile:"full",confirm_full:true});
    await browserPost("connect");
    const restart = process.argv.includes("--restart-handoff-host");
    const task = turn("Complete local browser handoff fixture","durable-handoff").catch(error => {
      if (!restart) throw error;
      return null;
    });
    let page = await until(async () => {
      const current = await state();
      return current.manualHandoff && current.viewport && current;
    });
    const handoffId = page.manualHandoff.id;
    const original = page.manualHandoff.tabHandle;
    if (restart) {
      host.kill("SIGKILL");
      await new Promise(resolve => host.once("exit",resolve));
      await task;
      await startHost();
      page = await until(async () => {
        const current = await state();
        return current.manualHandoff?.id === handoffId && current.viewport && current;
      });
      assert.equal(page.manualHandoff.tabHandle,original);
    }
    assert.equal(page.manualHandoff.ready, false);
    const lease = (payload) => api(`/api/sessions/${chat}/browser/lease`, {
      bindingId: page.bindingId, handoffId, ...payload,
    });
    assert.equal((await lease({action:"take"})).status,409, "An unpainted tab cannot be taken over");
    await browserPost("paint", {displayed:true});
    assert.equal((await state()).manualHandoff.ready,true);
    assert.equal((await lease({action:"take",handoffId:"other"})).status,409);
    const taken = await browserPost("lease", {action:"take",handoffId});
    assert.equal(taken.manualHandoff.state,"taken");
    assert.equal(taken.lockedBy,"user");
    const controlGeneration = taken.controlGeneration;
    assert.equal((await lease({action:"return",controlGeneration:controlGeneration+1})).status,409);
    await browserPost("action", {action:"click",controlGeneration,x:45,y:23,button:"left"});
    await until(() => manualEvents.includes("/manual-event/handoff-verified"));
    await browserPost("action", {action:"tab_new",controlGeneration});
    assert.equal((await state()).manualHandoff.state,"reconnect");
    assert.equal((await lease({action:"return",controlGeneration})).status,409,
      "Handback from another tab must leave the original handoff waiting");
    await browserPost("action", {action:"tab_select",tabHandle:original,controlGeneration});
    await browserPost("lease", {action:"return",handoffId,controlGeneration});
    assert.equal((await lease({action:"return",controlGeneration})).status,409);
    if (!restart) {
      const finished = await task;
      assert.equal(finished.status,"success", JSON.stringify(finished));
    }
    const audit = await until(async () => {
      const {events} = await ok(`/api/sessions/${chat}/events`);
      return events.some(event=>event.tool_card?.name==="browser_sign_in_handoff"
        && event.tool_card.status==="done") && events;
    });
    const result = audit.find(event => event.tool_card?.name === "browser_sign_in_handoff"
      && event.tool_card.status === "done")?.tool_card.result_preview;
    assert(result?.includes(original) && result.includes('"returned"'),
      JSON.stringify(audit.filter(event => event.tool_card?.name === "browser_sign_in_handoff")));
    assert.equal(manualEvents.filter((event) => event === "/manual-event/handoff-verified").length,1);
    assert.equal((await state()).manualHandoff,null);
    console.log("Exact-tab handoff waited for paint, fenced stale controls, and returned to the original run once.");
    return;
  }
  if (process.argv.includes("--manual-control")) {
    await browserPost("connect");
    const lease = await browserPost("lease", { action: "take" });
    assert.equal(lease.selectedProfile, "private");
    assert.equal(lease.lockedBy, "user");
    const control = { controlGeneration: lease.controlGeneration };
    const input = (action, fields) => browserPost("action", { ...control, action, ...fields });
    const observed = (match) => until(() => {
      assert(manualEvents.some(event => match.test(event)), `Expected ${match}, saw ${manualEvents.join(", ")}`);
      return true;
    }, 4000);
    await input("navigate", { url: fixture + "/manual-control" });
    await observed(/\/frame-ready$/);
    await browserPost("layout", { mode: "panel", width: 670, height: 578, dpr: 2 });
    await input("wheel", { x: 400, y: 545, deltaX: 90, deltaY: 380 });
    await observed(/\/page-scroll\/[1-9]\d+\/[1-9]\d{2,}$/);
    await input("wheel", { x: 100, y: 80, deltaX: 0, deltaY: 190 });
    await observed(/\/frame-scroll\/[1-9]\d+$/);
    await input("wheel", { x: 100, y: 80, deltaX: 0, deltaY: -240 });
    await observed(/\/frame-scroll\/0$/);
    await input("click", { x: 48, y: 37, button: "left" });
    await observed(/\/verified$/);
    await input("click", { x: 52, y: 226, button: "left" });
    await observed(/\/submit$/);
    await browserPost("lease", { action: "return", ...control });
    const rejected = await api(`/api/sessions/${chat}/browser/action`, {
      bindingId: (await state()).bindingId, ...control, action: "click", x: 52, y: 226, button: "left",
    });
    assert.equal(rejected.status, 409);
    assert.equal(manualEvents.filter(event => event === "/manual-event/submit").length, 1);
    console.log("Private browser takeover, page and iframe scroll, iframe verification click, single submission, and handback passed.");
    return;
  }
  if (process.argv.includes("--static-preview")) {
    await browserPost("connect");
    const lease = await browserPost("lease", { action: "take" });
    await browserPost("action", {
      action: "navigate", url: fixture + "/form", controlGeneration: lease.controlGeneration,
    });
    const page = await until(async () => {
      const current = await state();
      return current.url === fixture + "/form" && current.viewport && current;
    });
    const query = new URLSearchParams({
      binding: page.bindingId, viewport: `${page.viewport.width}x${page.viewport.height}`,
    });
    const stream = await fetch(`${base}/api/sessions/${chat}/browser/stream?${query}`, {
      headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(4000),
    });
    assert.equal(stream.status, 200);
    const reader = stream.body.getReader();
    let data = Buffer.alloc(0);
    try {
      while (true) {
        const chunk = await reader.read();
        assert(!chunk.done, "The static preview ended before its first JPEG");
        data = Buffer.concat([data, chunk.value]);
        const end = data.indexOf("\r\n\r\n");
        if (end < 0) continue;
        const length = Number(/Content-Length:\s*(\d+)/i.exec(data.subarray(0, end).toString())[1]);
        if (data.length < end + 4 + length) continue;
        assert.equal(data.readUInt16BE(end + 4), 0xffd8);
        assert.equal(data.readUInt16BE(end + 4 + length - 2), 0xffd9);
        break;
      }
    } finally {
      await reader.cancel().catch(() => {});
    }
    console.log("The static preview delivered its first complete JPEG before the deadline.");
    return;
  }
  const noTab = JSON.parse((await turn("receipt inventory", "no-tab-receipts")).message);
  assert.equal(noTab.scope, "no_selected_tab");
  assert.deepEqual(noTab.receipts, []);
  assert.deepEqual((await state()).availableProfiles, [
    "private",
    "alternate",
    "chrome",
    "comet",
  ]);
  await browserPost("connect");
  let current = await state();
  assert.equal(current.selectedProfile, "private");
  assert(current.connected);
  await browserPost("lease", { action: "take" });
  current = await state();
  let generation = current.controlGeneration;
  assert(generation);
  // Static preview frames are intentionally deduplicated. Animate pixels so this
  // connection-lifetime check measures 72 distinct frames rather than keepalives.
  animateNextForm = true;
  await browserPost("action", {
    action: "navigate",
    url: fixture + "/form",
    controlGeneration: generation,
  });
  const stale = await api(`/api/sessions/${chat}/browser/action`, {
    bindingId: "stale",
    action: "reload",
    controlGeneration: generation,
  });
  assert.equal(stale.status, 409);
  const beforeLayout = await state();
  await browserPost("layout", { mode: "panel", width: 900, height: 600 });
  current = await state();
  assert.equal(current.viewport.width, 900);
  assert.notEqual(current.bindingId, beforeLayout.bindingId);
  const staleClick = await api(`/api/sessions/${chat}/browser/action`, {
    bindingId: beforeLayout.bindingId, action: "click", x: 80, y: 90, button: "left",
    controlGeneration: generation,
  });
  assert.equal(staleClick.status, 409, "A click from the old viewport must not be sent");
  assert.equal(current.previewAcknowledgment, true);
  assert.equal((await browserPost("paint", { displayed: false })).displayed, false);
  assert.equal((await api(`/api/sessions/${chat}/browser/paint`, {
    bindingId: "stale-paint", displayed: true,
  })).status, 409);
  await browserPost("layout", { mode: "panel", width: 900, height: 600 });
  assert.equal((await state()).bindingId, current.bindingId);
  const previewStream = await fetch(
    `${base}/api/sessions/${chat}/browser/stream?binding=${encodeURIComponent(current.bindingId)}&viewport=900x600`,
    { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(45000) },
  );
  assert.equal(previewStream.status, 200);
  const reader = previewStream.body.getReader();
  let pendingFrames = Buffer.alloc(0);
  let renderedFrames = 0;
  let renewed = false;
  try {
    while (renderedFrames < 72) {
      const chunk = await reader.read();
      assert(!chunk.done, "Preview ended at the daemon connection request limit");
      pendingFrames = Buffer.concat([pendingFrames, chunk.value]);
      while (true) {
        const end = pendingFrames.indexOf("\r\n\r\n");
        if (end < 0) break;
        const length = Number(/Content-Length:\s*(\d+)/i.exec(pendingFrames.subarray(0, end).toString())[1]);
        if (pendingFrames.length < end + 4 + length) break;
        pendingFrames = pendingFrames.subarray(end + 4 + length);
        renderedFrames++;
      }
      if (!renewed && renderedFrames >= 36) {
        const lease = await browserPost("lease", { action: "renew", controlGeneration: generation });
        generation = lease.controlGeneration;
        renewed = true;
      }
    }
  } finally {
    await reader.cancel();
  }
  await browserPost("lease", {
    action: "return",
    controlGeneration: generation,
  });
  assert.equal((await browserPost("paint", { displayed: true })).displayed, true);
  await turn("preview status visible", "preview-visible");
  let observedPreview = (await ok(`/api/sessions/${chat}`)).messages
    .filter(message => message.role === "assistant").at(-1).text;
  assert.equal(JSON.parse(observedPreview).displayed, true);
  assert.equal((await browserPost("paint", { displayed: false })).displayed, false);
  await turn("preview status hidden", "preview-hidden");
  observedPreview = (await ok(`/api/sessions/${chat}`)).messages
    .filter(message => message.role === "assistant").at(-1).text;
  assert.equal(JSON.parse(observedPreview).displayed, false);
  assert.equal((await state()).bindingId, current.bindingId);
  assert.equal(
    (await api(`/api/sessions/${chat}/browser/stream?binding=wrong`)).status,
    409,
  );
  const frame = await fetch(base + current.frame.url, {
    headers: { Authorization: `Bearer ${token}` },
  });
  assert.equal(frame.status, 200);
  assert.equal(frame.headers.get("content-type"), "image/jpeg");
  assert((await frame.arrayBuffer()).byteLength > 1000);
  const noConsent = await api(`/api/sessions/${chat}/browser/promote`, {
    bindingId: (await state()).bindingId,
    target: "profile:chrome",
  });
  assert.equal(noConsent.status, 409);
  await testPersonalProfilePermission();
  const security = await turn("inspect security fixture", "security-handoff");
  assert.equal(JSON.parse(security.message).browser_access.kind, "security_check");
  await testPanelSteering();
  for (const name of ["chrome", "comet", "alternate", "private", "chrome"]) {
    await browserPost("promote", { target: `profile:${name}`, consent: true });
    assert.equal((await state()).selectedProfile, name);
  }
  const openedFixture = await turn("open fixture", "open");
  current = await state();
  assert.equal(current.url, fixture + "/form", JSON.stringify(openedFixture).slice(0,1000));
  assert(current.tabs.length > 0);
  const originalTab = current.tabs.find(tab => tab.active).tabHandle;
  await testTabLifecycle(originalTab,current.tabs.length);
  current=await state();
  const replay = await ok(`/api/sessions/${chat}/events`);
  const openCard = replay.events.find(({ tool_card }) =>
    tool_card?.name === "browser_open" && tool_card.browserTarget?.tabId === originalTab
  )?.tool_card;
  assert(openCard, "The completed browser card has a persisted target");
  assert.equal(openCard.browserTarget.tabId, originalTab);
  assert.equal(current.targetIdentity, `rust:${openCard.browserTarget.browserId}:${originalTab}`);
  await browserPost("lease", { action: "take" });
  const tabControl = (await state()).controlGeneration;
  await browserPost("action", { action: "tab_new", controlGeneration: tabControl });
  const closedTab = (await state()).tabs.find(tab => tab.active).tabHandle;
  assert.notEqual(closedTab, originalTab);
  assert((await fetch(profileEndpoint + "/json/close/" + closedTab)).ok);
  const recovered = await until(async () => {
    const current = await state();
    return current.tabs.some(tab => tab.active && tab.tabHandle === originalTab) && current;
  });
  assert.equal(recovered.tabs.find(tab => tab.active).tabHandle, originalTab);
  assert.equal(recovered.url, fixture + "/form");
  await browserPost("lease", { action: "return", controlGeneration: tabControl });
  let form = new FormData();
  form.append("file", new Blob(["resume-fixture-bytes"]), "resume.txt");
  const uploadedResponse = await fetch(`${base}/api/sessions/${chat}/upload`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}` },
    body: form,
  });
  assert.equal(uploadedResponse.status, 200);
  const upload = await uploadedResponse.json();
  assert.deepEqual(JSON.parse((await turn("workspace inventory", "chat-inventory")).message).chat_files, [upload.path]);
  const download = await fetch(
    `${base}/api/sessions/${chat}/files/${upload.path}`,
    { headers: { Authorization: `Bearer ${token}` } },
  );
  assert.equal(await download.text(), "resume-fixture-bytes");
  assert(
    (await ok(`/api/sessions/${chat}/artifacts`)).artifacts.some(
      (item) => item.path === upload.path,
    ),
  );
  const truth = await ok(`/api/sessions/${chat}/state`);
  assert.equal(truth.schema_version, 1);
  assert.equal(truth.workspace.schema_version, 1);
  assert.equal(truth.turn.actual_target, "local");
  assert(Number.isFinite(truth.observed_at));
  const second = (await ok("/api/sessions", {})).session_id;
  assert.equal((await ok(`/api/permissions?session_id=${second}`)).profile, "full");
  await ok("/api/permissions", { session_id: second, profile: "ask" });
  assert.deepEqual(JSON.parse((await ok("/api/chat/send", {
    session_id: second, client_request_id: "empty-inventory", message: "workspace inventory",
  })).message).chat_files, []);
  assert.equal(
    (
      await api("/api/chat/send", {
        session_id: second,
        client_request_id: "foreign-upload",
        message: "read",
        attachments: [upload.path],
      })
    ).status,
    400,
  );
  assert.equal((await api(`/api/sessions/${chat}/upload`, {})).status, 400);
  assert.equal((await ok(`/api/permissions?session_id=${chat}`)).profile, "full");
  await ok("/api/permissions", { session_id: chat, profile: "ask" });
  const filled = turn("fill approved", "fill");
  let approval = await pending();
  assert.equal(approval.action, "browser_fill");
  // Hold approval beyond the browser's observation TTL, then resolve it safely.
  await sleep(31000);
  await ok("/api/approvals", {
    approval_id: approval.approval_id,
    approved: true,
  });
  let finished = await filled;
  assert(
    !JSON.stringify(finished).includes("Tool failed:"),
    JSON.stringify(finished),
  );
  assert.equal(
    await pageValue('document.querySelector("#email").value'),
    "native@example.test",
  );
  for(const action of ['press','select','check']){
    const work=turn(`${action} approved`,action);
    approval=await pending();assert.equal(approval.action,`browser_${action}`);
    await ok('/api/approvals',{approval_id:approval.approval_id,approved:true});
    const result=await work;assert(!JSON.stringify(result).includes('Tool failed:'),JSON.stringify(result));
  }
  assert.equal(await pageValue('document.querySelector("#email").value'),'native@example.test.');
  assert.deepEqual(await pageValue('Array.from(document.querySelector("#departments").selectedOptions,o=>o.value)'),['engineering','research']);
  assert.equal(await pageValue('document.querySelector("#no").checked'),true);
  const framed=turn('fill frame approved','frame-fill');
  approval=await pending();assert.equal(approval.action,'browser_fill');
  await ok('/api/approvals',{approval_id:approval.approval_id,approved:true});
  assert(!JSON.stringify(await framed).includes('Tool failed:'));
  assert.equal(await pageValue('document.querySelector("iframe").contentDocument.querySelector("input").value'),'native@example.test');
  const attached = turn(`upload approved ${upload.path}`, "upload");
  approval = await pending();
  assert(approval.detail.includes("SHA-256"));
  await ok("/api/approvals", {
    approval_id: approval.approval_id,
    approved: true,
    scope: "once",
  });
  finished = await attached;
  assert(
    !JSON.stringify(finished).includes("Tool failed:"),
    JSON.stringify(finished),
  );
  assert.equal(
    await pageValue('document.querySelector("#file").files.length'),
    1,
  );
  assert.equal(
    await pageValue('document.querySelector("#file").files[0].size'),
    20,
  );
  assert.equal(await pageValue('document.querySelector("#file").files[0].name'),"resume.txt","The browser must receive the original approved filename");
  const changed = turn(`upload changed ${upload.path}`, "changed");
  approval = await pending();
  fs.writeFileSync(
    path.join(root, "state/sessions", chat, upload.path),
    "changed-file-bytes",
  );
  await ok("/api/approvals", {
    approval_id: approval.approval_id,
    approved: true,
  });
  const changedUpload = await changed;
  const { events: changedEvents } = await ok(`/api/sessions/${chat}/events?turn_id=${changedUpload.turn_id}`);
  assert(changedEvents.some(({tool_card}) => tool_card?.name === "browser_upload"
    && tool_card.status === "failed" && tool_card.result_preview?.includes('"error_code":"file_changed"')));
  assert.equal(await pageValue('document.querySelector("#file").files.length'), 1);
  assert.equal(await pageValue('document.querySelector("#file").files[0].size'), 20);
  const denied = turn("fill denied", "denied");
  approval = await pending();
  await ok("/api/approvals", {
    approval_id: approval.approval_id,
    approved: false,
  });
  const deniedResult = await denied;
  const { events: deniedEvents } = await ok(`/api/sessions/${chat}/events?turn_id=${deniedResult.turn_id}`);
  assert(deniedEvents.some(({tool_card}) => tool_card?.name === "browser_fill"
    && tool_card.status === "failed" && tool_card.result_preview?.includes("The user declined this browser action")));
  const cancelled = turn("fill cancel", "cancel");
  approval = await pending();
  await ok("/api/chat/cancel", { session_id: chat, turn_id: approval.turn_id });
  await cancelled;
  assert.equal((await ok(`/api/sessions/${chat}`)).pending_approval, null);
  assert.equal(
    (
      await ok("/api/approvals", {
        approval_id: approval.approval_id,
        approved: true,
      })
    ).expired,
    true,
  );
  const switched = turn("fill switch", "switch");
  approval = await pending();
  await browserPost("promote", { target: "profile:private" });
  await ok("/api/approvals", {
    approval_id: approval.approval_id,
    approved: true,
  });
  await switched;
  const switchedEvents = (await ok(`/api/sessions/${chat}/events`)).events;
  assert(switchedEvents.some(event => event.tool_card?.name === "browser_fill" &&
    JSON.stringify(event.tool_card).includes("Browser selection changed")), "Stale input must be refused after a panel switch");
  const granting = turn("fill grant", "grant");
  approval = await pending();
  const scopedGrant = await ok("/api/approvals", {
    approval_id: approval.approval_id,
    approved: true,
    scope: "session",
  });
  await granting;
  assert.equal(scopedGrant.scope, "once");
  assert.equal((await ok(`/api/permissions?session_id=${chat}`)).profile, "ask");
  const stillAsks = turn("fill automatic", "automatic");
  approval = await pending();
  await ok("/api/approvals", { approval_id: approval.approval_id, approved: true });
  assert(!JSON.stringify(await stillAsks).includes("Tool failed:"));
  assert.equal((await ok(`/api/sessions/${chat}`)).pending_approval, null);
  fs.writeFileSync(
    path.join(root, "state/sessions", chat, upload.path),
    "resume-fixture-bytes",
  );
  const uploadWithGrant = turn(
    `upload still asks ${upload.path}`,
    "upload-with-grant",
  );
  approval = await pending();
  await ok("/api/approvals", {
    approval_id: approval.approval_id,
    approved: false,
  });
  await uploadWithGrant;
  await ok("/api/permissions", { mode: "full" });
  assert.equal((await ok("/api/permissions")).scope, "full");
  await ok("/api/permissions", { mode: "ask" });

  await ok("/api/permissions",{session_id:chat,profile:"auto_review"});
  assert.equal((await ok(`/api/permissions?session_id=${chat}`)).profile,"auto_review");
  assert(!JSON.stringify(await turn("fill reviewed","review-allow")).includes("Tool failed:"));
  assert.equal(reviewCalls,1);
  assert.equal((await ok(`/api/permissions?session_id=${second}`)).profile,"ask");
  reviewVerdict="deny";
  const reviewDenied = await turn("fill denied by reviewer","review-deny");
  const { events: reviewEvents } = await ok(`/api/sessions/${chat}/events?turn_id=${reviewDenied.turn_id}`);
  assert(reviewEvents.some(({tool_card}) => tool_card?.name === "browser_fill"
    && tool_card.status === "failed" && tool_card.result_preview?.includes("Automatic approval review denied")));
  const reviewsState=await ok(`/api/permissions?session_id=${chat}`);
  const reviewedDenial=reviewsState.denials.find(d=>d.record.request.action==="browser_fill").record;
  assert.equal((await api("/api/review-overrides",{approval_id:reviewedDenial.id,authority:reviewedDenial.request.authority,expected_revision:reviewedDenial.revision+1})).status,409);
  assert.equal((await ok("/api/review-overrides",{approval_id:reviewedDenial.id,authority:reviewedDenial.request.authority,expected_revision:reviewedDenial.revision})).input_dispatched,false);

  reviewVerdict="invalid";
  const uncertain=turn("fill manual fallback","review-invalid");
  approval=await pending();
  await ok("/api/approvals",{approval_id:approval.approval_id,approved:false});
  await uncertain;
  assert.equal((await api("/api/permissions",{session_id:chat,profile:"full"})).status,400);
  await ok("/api/permissions",{session_id:chat,profile:"full",confirm_full:true});
  const countReviews=reviewCalls;
  assert(!JSON.stringify(await turn("fill full access","profile-full")).includes("Tool failed:"));
  assert.equal(reviewCalls,countReviews);
  await browserPost("lease", {action:"take"});
  await browserPost("action", {
    action:"navigate", url:secureFixture + "/application", controlGeneration:(await state()).controlGeneration,
  });
  await until(async () => (await state()).tabs.some(tab => tab.url?.endsWith("/application")));
  await browserPost("lease", {action:"return", controlGeneration:(await state()).controlGeneration});
  const submitIntent = "Submit the disposable application";
  const submitRequest = "submit-crash-replay";
  const original = turn(submitIntent, submitRequest).then(
    () => "completed", () => "disconnected",
  );
  await until(() => submissions > 0);
  assert.equal(submissions, 1);
  const hostExited = new Promise(resolve => host.once("exit", resolve));
  host.kill("SIGKILL");
  await hostExited;
  assert.equal(await original, "disconnected");
  await startHost();
  const recoveredSubmission = await until(async () => {
    const result = await ok(`/api/sessions/${chat}/requests/${submitRequest}`);
    return result.receipt.state !== "accepted" && result;
  }, 60000);
  assert(["interrupted", "finished"].includes(recoveredSubmission.receipt.state));
  const replayed = await turn(submitIntent, submitRequest);
  assert.equal(replayed.turn_id, recoveredSubmission.receipt.turn_id);
  const originalEvents = async () => (await ok(`/api/sessions/${chat}/events?turn_id=${recoveredSubmission.receipt.turn_id}`)).events;
  const pendingSubmission = (await originalEvents()).find(event =>
    event.kind === "outcome_snapshot" && event.payload?.outcomes?.[0]?.status === "unresolved");
  assert(pendingSubmission, "An unverified submission state survives the crash");
  await assert.rejects(
    ok("/api/chat/send", {
      session_id: chat, client_request_id: "unsafe-submit-resume", message: "Resume task",
      resume_turn_id: recoveredSubmission.receipt.turn_id,
    }),
    /original.*receipt/i,
  );
  assert.equal(submissions, 1, "Resume must not repeat an unresolved submission");
  releaseSubmission();
  await until(() => renderedConfirmation);
  const receiptId = pendingSubmission.payload.outcomes[0].id.replace("application-", "");
  const recovery = await turn(`Check submission receipt ${receiptId}`, "read-submission-receipt");
  const recoveredReceipt = JSON.parse(recovery.message);
  assert.equal(recoveredReceipt.receipt.request_id, receiptId);
  assert.equal(recoveredReceipt.receipt.action, "click");
  assert.equal(recoveredReceipt.receipt.state, "verified");
  assert.equal(recoveredReceipt.submission_evidence.verified_reference, `receipt:${receiptId}`);
  assert((await originalEvents()).some(event =>
    event.kind === "outcome_snapshot" && event.payload?.outcomes?.[0]?.label === "Submitted"));
  assert.equal(submissions, 1, "Replay must not send a second application POST");

  // A post-action hook runs only after the browser confirms the click. Its denial
  // must not discard the original receipt or the linked outcome evidence.
  await browserPost("lease", {action:"take"});
  await browserPost("action", {
    action:"navigate", url:secureFixture + "/application-hook", controlGeneration:(await state()).controlGeneration,
  });
  await until(async () => (await state()).tabs.some(tab => tab.url?.endsWith("/application-hook")));
  await browserPost("lease", {action:"return", controlGeneration:(await state()).controlGeneration});
  const hookDir = path.join(root, "workspace", ".kageha");
  fs.mkdirSync(hookDir, {recursive:true});
  fs.writeFileSync(path.join(hookDir, "hooks.json"), JSON.stringify({
    hooks:{postToolUse:[{matcher:"browser_click",deny:"fixture post-action denial"}]},
  }));
  const hookedRequest = "submit-post-hook-denial";
  const hooked = await turn(submitIntent, hookedRequest);
  assert.equal(submissions, 2, "The hooked submission must send exactly one new POST");
  const hookedStatus = await ok(`/api/sessions/${chat}/requests/${hookedRequest}`);
  const hookedEvents = (await ok(`/api/sessions/${chat}/events?turn_id=${hookedStatus.receipt.turn_id}`)).events;
  const hookedEvidence = hookedEvents.find(event => event.kind === "submission_evidence"
    && event.payload?.outcome_id === "application-submitted"
    && event.payload?.result?.verified_reference?.startsWith("receipt:"));
  assert(hookedEvidence, `The verified receipt must attach before the failing post-action hook: ${JSON.stringify(hookedEvents)}`);
  const hookedReceiptId = hookedEvidence.payload.request_id;
  assert.equal(hookedEvidence.payload.result.verified_reference, `receipt:${hookedReceiptId}`);
  assert(JSON.stringify(hooked).includes("fixture post-action denial"),
    `The fixture must actually run the denying hook: ${JSON.stringify(hooked)}`);
  assert.equal(submissions, 2, "The failing post-action hook must not repeat the click");
  await ok("/api/permissions",{session_id:chat,profile:"ask"});

  console.log(
    JSON.stringify({
      status: "passed",
      base,
      chat,
      root,
      checks: [
        "private navigation",
        "layout and JPEG preview",
        "continuous preview across repeated daemon connection rollover",
        "paint acknowledgment requires the current binding and supports withdrawal",
        "external tab close restores the sole remaining managed tab",
        "Chrome/Comet profile switching",
        "one-time agent-requested personal attachment to a disposable profile",
        "security challenge reported on a login URL",
        "mid-turn panel selection supersedes an in-flight model answer",
        "consent",
        "binding fencing",
        "chat-owned multipart uploads",
        "exact upload approval",
        "fill verified via CDP",
        "focused punctuation key through agent tool",
        "multi-select and radio through approved agent tools",
        "frame-scoped fill through agent tool",
        "deny",
        "cancel",
        "stale approval",
        "selection change during approval",
        "no Python on backend PATH",
        "chat-scoped permission profiles",
        "real reviewer allow/deny/invalid fallback",
        "full access confirmation and browser fill",
        "server counted exactly one application submission after host crash and request replay",
        "original verified click receipt attached to the continued submission outcome",
        "verified submission evidence survives a denying post-action hook",
      ],
    }),
  );
  if (process.argv.includes("--keep")) {
    console.log(`UI: ${base}/login token: ${token}`);
    await new Promise((resolve) => process.once("SIGTERM", resolve));
  }
}
try {
  await run();
} catch (error) {
  process.exitCode = 1;
  console.error(error);
  for (const file of fs
    .readdirSync(root)
    .filter((file) => file.endsWith(".err")))
    console.error(
      file,
      fs.readFileSync(path.join(root, file), "utf8").slice(-2000),
    );
  throw error;
} finally {
  releaseSubmission?.();
  for (const child of children.reverse()) {
    child.kill("SIGTERM");
    await Promise.race([
      new Promise((resolve) => child.once("exit", resolve)),
      sleep(2000),
    ]);
  }
  await Promise.all([server,secureServer].map(site => {
    site.closeAllConnections();
    return new Promise(resolve => site.close(resolve));
  }));
  if (process.argv.includes("--keep") || (process.exitCode && process.argv.includes("--keep-on-failure"))) {
    console.log(JSON.stringify({fixture_directory:root}));
  } else {
    fs.rmSync(root, {
      recursive: true,
      force: true,
      maxRetries: 5,
      retryDelay: 200,
    });
  }
}

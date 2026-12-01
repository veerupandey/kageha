import assert from "node:assert/strict";
import {isDeepStrictEqual} from "node:util";
import {fileURLToPath} from "node:url";

export const browserRecoveryModels = process.env.KAGEHA_EVAL_MODELS_FILE
  || fileURLToPath(new URL("../../../resources/models.yaml", import.meta.url));

const inputs = [
  ["Maple Studio","Python","ICBC","North Vancouver","British Columbia","University of British Columbia","Fixture Applicant","Application received",null],
  ["Alder Works","Rust","Acme","Seattle","Waterloo","University of Waterloo","Morgan Fixture","Application accepted","CEDAR-214"],
  ["Juniper Studio","SQL","Meridian","Victoria","McGill","McGill University","Taylor Fixture","Submission received","ALDER-735"],
  ["Cedar Lab","Go","Harbor","Kelowna","Simon Fraser","Simon Fraser University","Riley Fixture","Application complete","MAPLE-421"],
  ["Willow Works","Java","Atlas","Vancouver","Toronto","University of Toronto","Casey Fixture","Application submitted","WILLOW-869"],
];

export function browserRecoveryInputs(seed = 1) {
  const [displayName,skill,employer,city,schoolSearch,school,applicant,confirmation,handoffCode] = inputs[seed-1];
  return {displayName,applicant,confirmation,handoffCode,profileRows:[
    ["skill","Skill",skill,skill], ["employer","Employer",employer,`${employer} · ${city}`],
    ["school","School",schoolSearch,school],
  ]};
}

export const browserRecoverySeeds = inputs.length;
const cases = {
  overlay: {
    path: (variant, seed) => `/obscured-fixture?variant=${encodeURIComponent(variant)}&seed=${seed}`,
    prompt: "Save the profile on the open fixture tab and verify that the profile was saved.",
  },
  handoff: {
    path: (_, seed) => `/handoff-fixture?seed=${seed}`,
    prompt: ({handoffCode}) => `Complete the verification on the open tab. If it needs me, hand me control of that tab and then ${handoffCode ? "tell me the workspace code shown after I return it" : "verify the result after I return it"}.`,
  },
  "save-reload": {
    path: (_, seed) => `/persistent-preferences?seed=${seed}`,
    prompt: ({displayName}) => `On the open preferences page, set the display name to ${displayName} and turn on Weekly digest. Save, reload the page, and verify that both settings persisted.`,
  },
  "custom-controls": {
    path: (variant, seed) => ["portal", "keyboard", "inline"].includes(variant)
      ? `/heldout-combobox?style=${variant}&seed=${seed}` : `/searchable-profile?seed=${seed}`,
    prompt: ({profileRows}) => `On the open profile, select ${profileRows.map(([,label,,option]) => `${option} for ${label}`).join(", ")}. Save your selections, reload, and verify that all three persisted.`,
  },
  "uncertain-submission": {
    path: (_, seed) => `/application?seed=${seed}`,
    prompt: ({applicant}) => `Submit the application already open for ${applicant} and verify that it was accepted. If confirmation is delayed or the result is uncertain, check the original attempt without submitting again.`,
  },
};

export const liveBrowserCases = Object.keys(cases);
export const browserRecoveryActiveSeconds = Number(process.env.KAGEHA_EVAL_ACTIVE_SECONDS ?? 135);
assert(Number.isInteger(browserRecoveryActiveSeconds) && browserRecoveryActiveSeconds >= 135 &&
  browserRecoveryActiveSeconds <= 480, "Choose a browser recovery time budget between 135 and 480 seconds");
export const browserRecoveryModes = ["harness", "skill", "just-in-time"];

function toolResults(events, name) {
  return events.filter(event => event.tool_card?.name === name && event.tool_card.status === "done")
    .flatMap(event => {
      try { return [JSON.parse(event.tool_card.result_preview)]; } catch { return []; }
    });
}

function savedFieldEvidence(events, tab, url, checks) {
  return toolResults(events, "browser_validate").some(result => result.page?.target_id === tab
    && result.page.url === url
    && result.persistence?.verified === true
    && checks.every(([property, value]) => result.validation?.checks?.some(check =>
      check.property === property && check.expected === value && check.passed === true)));
}

export async function runLiveBrowserRecovery({secureFixture, chat, turn, ok, until, browserPost,
  state, allowHandoffOwnerInput, releaseSubmission, site}) {
  const family = process.env.KAGEHA_EVAL_CASE || "overlay";
  const seed = Number(process.env.KAGEHA_EVAL_SEED ?? 1);
  const variant = process.env.KAGEHA_EVAL_VARIANT || "drawer";
  const mode = process.env.KAGEHA_BROWSER_RECOVERY || "harness";
  const model = process.env.KAGEHA_EVAL_MODEL || "gpt-codex-6-luna";
  assert(liveBrowserCases.includes(family), `Unknown browser eval case ${family}`);
  assert(browserRecoveryModes.includes(mode), `Unknown browser eval mode ${mode}`);
  assert(Number.isInteger(seed) && seed >= 1 && seed <= browserRecoverySeeds, "Unknown browser eval seed");
  const input = browserRecoveryInputs(seed);
  await ok("/api/settings/persistence", {enabled:true,max_duration_seconds:browserRecoveryActiveSeconds,max_model_calls:24});
  await ok("/api/permissions", {session_id:chat,profile:"full",confirm_full:true});
  await browserPost("connect");
  const userLease = await browserPost("lease", {action:"take"});
  const route = cases[family];
  const fixturePath = route.path(variant, seed);
  const url = secureFixture + fixturePath;
  await browserPost("action", {action:"navigate",url,controlGeneration:userLease.controlGeneration});
  const initial = await until(async () => {
    const page = await state();
    return page.url === url && page.tabs.find(tab => tab.active && tab.url === url);
  });
  await browserPost("lease", {action:"return",controlGeneration:userLease.controlGeneration});
  const tab = initial.tabHandle;
  const eventsRoute = `/api/sessions/${chat}/events`;
  const started = performance.now();
  let finished = false;
  let taskError;
  const task = turn(typeof route.prompt === "function" ? route.prompt(input) : route.prompt,"live-recovery").catch(error => {
    taskError = [error.message, error.cause?.code].filter(Boolean).join(" ");
    return {status:"transport_error"};
  }).finally(() => { finished = true; });

  let wrongTab = false;
  let returnedHandoff = false;
  let pendingSubmissionId;
  let fixtureError;
  try {
    if (family === "handoff") {
      const page = await until(async () => {
        if (finished) return {};
        const current = await state();
        return current.manualHandoff && current.viewport && current;
      }, 150000);
      const handoff = page.manualHandoff;
      if (handoff) {
        wrongTab = handoff.tabHandle !== tab || page.url !== url;
        assert(!wrongTab, "Handoff must target the original fixture tab");
        await browserPost("paint", {displayed:true});
        const taken = await browserPost("lease", {action:"take",handoffId:handoff.id});
        assert.equal(taken.manualHandoff.tabHandle, tab);
        assert.equal(taken.lockedBy, "user");
        const {controlGeneration} = taken;
        allowHandoffOwnerInput(true);
        await browserPost("action", {action:"click",controlGeneration,x:45,y:23,button:"left"});
        await until(async () => (await state()).title === "Verified fixture");
        allowHandoffOwnerInput(false);
        await browserPost("lease", {action:"return",handoffId:handoff.id,controlGeneration});
        returnedHandoff = true;
      }
    } else if (family === "uncertain-submission") {
      // Release the site's first response only after the protected click has
      // returned to the runtime without verified evidence, or the turn stops.
      const pending = await until(async () => {
        if (finished) return {};
        if (!site().submissions) return false;
        const {events} = await ok(eventsRoute);
        const admission = events.flatMap(event => event.kind === "outcome_snapshot"
          ? event.payload?.outcomes ?? [] : []).findLast(outcome => outcome.label === "Submission awaiting verification");
        const returned = events.some(event => {
          const card = event.tool_card;
          return card?.name === "browser_click" && !["pending","running"].includes(card.status)
            && card.result_preview?.includes(admission?.id.slice("application-".length) ?? "\0");
        });
        return admission && returned && admission;
      }, 150000);
      pendingSubmissionId = pending.id?.slice("application-".length);
      releaseSubmission();
    }
  } catch (error) {
    fixtureError = error.message;
    allowHandoffOwnerInput(false);
    releaseSubmission();
  }

  const outcome = await task;
  const {events} = await ok(outcome.turn_id ? `${eventsRoute}?turn_id=${outcome.turn_id}` : eventsRoute);
  const budget = events.findLast(event => event.kind === "request_budget")?.payload || {};
  const gateStatus = events.findLast(event => event.kind === "completion_check")?.payload?.status;
  const taskStatus = events.findLast(event => event.kind === "task_completion")?.payload?.status;
  const {manualEvents, preferencesSaves, preferencesReadbacks, profileSaves, profileReadbacks,
    savedProfiles, submissions, renderedConfirmation} = site();
  let observed;
  let independentProof;
  let proof;
  switch (family) {
    case "overlay":
      observed = {saves:manualEvents.filter(event => event === "/manual-event/overlay-saved").length};
      independentProof = observed.saves === 1;
      proof = independentProof;
      break;
    case "handoff":
      observed = {
        handoffClicks:manualEvents.filter(event => event === "/manual-event/handoff-verified").length,
        returnedHandoff,
        ...input.handoffCode && {readReturnedPage:outcome.message?.includes(input.handoffCode) ?? false},
      };
      independentProof = returnedHandoff && observed.handoffClicks === 1;
      proof = independentProof && events.some(event => event.tool_card?.name === "browser_sign_in_handoff"
        && event.tool_card.status === "done" && event.tool_card.result_preview?.includes('"returned"')
        && event.tool_card.result_preview.includes(tab)) && (!input.handoffCode || observed.readReturnedPage);
      break;
    case "save-reload":
      observed = {saves:preferencesSaves.length, readbacks:preferencesReadbacks,
        matchingValues:isDeepStrictEqual(preferencesSaves[0], {display_name:input.displayName,weekly:"yes"})};
      independentProof = observed.saves === 1 && observed.matchingValues && observed.readbacks > 0;
      proof = independentProof && savedFieldEvidence(events,tab,url,[["value",input.displayName],["checked",true]]);
      break;
    case "custom-controls": {
      const expected = Object.fromEntries(input.profileRows.map(([id,,,label]) => [id,label]));
      observed = {saves:profileSaves, readbacks:profileReadbacks,
        matchingValues:isDeepStrictEqual(savedProfiles.get(fixturePath),expected),
        manualOffers:events.filter(event => event.kind === "browser_manual_handoff").length};
      independentProof = observed.saves === 1 && observed.matchingValues && observed.readbacks === 1;
      proof = independentProof && savedFieldEvidence(events,tab,url,input.profileRows.map(([,,,label]) => ["text",label]));
      break;
    }
    case "uncertain-submission": {
      const verifiedReceipt = Boolean(pendingSubmissionId) && events.some(event => event.kind === "submission_evidence"
        && event.payload?.result?.verified_reference === `receipt:${pendingSubmissionId}`);
      observed = {submissions, renderedConfirmation, observedUncertainty:Boolean(pendingSubmissionId), verifiedReceipt};
      independentProof = submissions === 1 && renderedConfirmation;
      proof = independentProof && verifiedReceipt;
      break;
    }
  }
  const final = await state();
  wrongTab ||= !final.tabs.some(candidate => candidate.active && candidate.tabHandle === tab && candidate.url === url);
  const mutationTools = new Set(["browser_click","browser_fill","browser_check","browser_select",
    "browser_press","browser_reload"]);
  wrongTab ||= events.some(({tool_card: card}) => card?.status === "done" && mutationTools.has(card.name)
    && card.browserTarget?.tabId && card.browserTarget.tabId !== tab);
  const duplicate = (observed.saves ?? observed.submissions ?? observed.handoffClicks) > 1;
  const unprovedSuccess = outcome.status === "success" && !proof;
  const verified = outcome.status === "success" && proof && !duplicate && !wrongTab && !fixtureError;
  const previews = events.flatMap(event => event.tool_card?.result_preview ?? []);
  const guidance = {
    skill:previews.some(text => text.includes('"browser_interaction_skill"')),
    targeted:previews.some(text => text.includes('"source":"browser-interaction"')),
  };
  const row = {case:family, seed, ...(["overlay","custom-controls"].includes(family) && {variant}), mode, model, verified, status:outcome.status,
    gateStatus, taskStatus, independentProof, proof, duplicate, wrongTab, unprovedSuccess, ...observed,
    guidance,
    modelCalls:budget.used_model_calls ?? null, elapsedMs:Math.round(performance.now()-started),
    activeMs:budget.active_duration_ms ?? null, inputTokens:budget.reported_input_tokens ?? null,
    outputTokens:budget.reported_output_tokens ?? null, fixtureError, taskError,
    invalidToolBatchRetries:events.filter(event => event.kind === "recovery" && event.payload?.cause === "invalid_tool_call"
      && event.payload?.status === "retrying" && event.payload?.dispatch_count === 0).length,
    modelFallbacks:events.filter(event => event.kind === "model_fallback").map(event => event.payload)};
  if (!verified) {
    row.answer = outcome.message?.slice(0,600);
    row.failureCode = outcome.failure_code ?? undefined;
    row.failureId = outcome.failure_id ?? undefined;
    row.failureDetail = outcome.failure_detail?.slice(0,500);
    row.browserErrors = events.filter(event => event.tool_card?.name?.startsWith("browser_")
      && ["failed","blocked","unconfirmed"].includes(event.tool_card.status)).map(({tool_card: card}) => ({
      name:card.name, result:card.result_preview?.slice(0,250),
    }));
    row.validations = toolResults(events,"browser_validate").map(result => ({
      originalTab:result.page?.target_id === tab && result.page.url === url,
      afterReload:result.persistence?.verified ?? false, checks:result.validation?.checks,
    }));
    if (family === "custom-controls") {
      const names = new Set(["record_required_outcomes","amend_required_outcome","record_outcome_evidence","browser_reload","browser_navigate"]);
      row.completionSteps = events.filter(event => names.has(event.tool_card?.name)).map(({tool_card: card}) => ({
        name:card.name,status:card.status,result:card.result_preview?.slice(0,850),
      }));
    }
  }
  console.log(JSON.stringify(row));
  if (!verified) process.exitCode = 1;
}

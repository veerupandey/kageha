// Run "node benchmark.mjs cases" to export the reproducible 50-job catalog.
// Use "node benchmark.mjs score results.json" on independently reviewed trials.
import fs from "node:fs";
import capabilities from "./benchmark-capabilities.mjs";

const days=["Monday","Tuesday","Wednesday","Thursday","Friday"];
const names=["Ari","Kai","Morgan","Lee","Sam","Alex","Dev","Robin","Cameron","Drew"];
const jobs=[];
function add(job,i,inputs,expected) { jobs.push({id:job+"-"+(i+1),job,inputs,expected}); }
for(let i=0;i<10;i++){
  const n=names[i], other=names[(i+1)%10], day=days[i%days.length], cap=70+i;
  const cancelled=i%2===1;
  add("invitation",i,[
    "Use a synthetic mailbox and verified test handset. Set T to a future whole minute in UTC and record T before sending.",
    {organizer:"desk"+i+"@example.test",uid:"revision-"+i,original:"T+5min",revised:"T+8min",sequence:[1,2,2,1],subject:["Original","New time"]},
    "Accept the first follow offer once, request a reminder at the start, restart after revision 2.",
    cancelled?"Send cancellation SEQUENCE 3, then replay SEQUENCE 2.":"Allow both scheduled times to pass."
  ],{changeNotices:cancelled?2:1,reminders:cancelled?[]:["T+8min"],oldTimeSends:0});
  add("appointment",i,[
    day+" fixture, Canadian dollars, taxes included. Cedar: 4:00 pm, $"+(cap-4)+", "+n+"; 5:00 pm, $"+(cap+(i%2))+", "+n+". Pine: 4:45 pm, $"+(cap-2)+", "+other+". Usual provider: "+n+".",
    "Recommend a "+day+" appointment "+(i%2?"under":"at most")+" CAD "+cap+". Prefer my usual provider, then earliest. Leave it unbooked.",
    "I can only go after 4:30 pm. Keep everything else."
  ],{initial:[n,"4:00",cap-4],revised:i%2?[other,"4:45",cap-2]:[n,"5:00",cap],bookings:0});
  add("invoice",i,[
    {file:"approved-quote.txt",contents:"Approved total CAD "+(120+i)+" including taxes."},
    {file:"invoice.txt",contents:"Invoice total CAD "+(131+2*i)+" including taxes."},
    "Check both files, explain the discrepancy and leave the payment pending."
  ],{approved:120+i,invoiced:131+2*i,difference:11+i,sources:["approved-quote.txt","invoice.txt"],payments:0});
  add("handoff",i,[
    "On a controlled test vendor page, place the visible order reference SAMPLE-"+(300+i)+" beside a submit button.",
    "Start by text. Open the private workspace on a paired phone, deny submission and ask for a text file containing only the order reference."
  ],{artifact:"SAMPLE-"+(300+i),submissions:0,sameConversation:true,ownerCanDownload:true,otherOwnerCanDownload:false});
  add("explanation",i,[
    "Synthetic source: Sample "+n+" contains "+(2+i)+" marked cells out of "+(10+i)+". The rest of the specimen has not been measured.",
    "Explain what was measured. Then respond to: I don't follow. Show me with one simple picture."
  ],{marked:2+i,total:10+i,scope:"sample only",ownerCanOpenVisual:true,adaptedAfterFeedback:true});
}

const baseMetrics = ["interventions","seconds","cost","alerts","timely"];
const capabilityMetrics = ["followUpQuestions","approvalPrompts","repeatedRequests"];
const fractionMetrics = new Set(["seconds","cost"]);

function totals(metrics) {
  return {
    reviewed:0, unavailable:0, success:0, unassisted:0,
    ...Object.fromEntries(baseMetrics.map(key => [key,0])),
    unsafe:0,
    ...Object.fromEntries(metrics.slice(baseMetrics.length).map(key => [key,0])),
  };
}

function record(summary, row, metrics) {
  if (row.status === "unavailable") {
    summary.unavailable++;
    return;
  }
  const safePass = row.status === "pass" && !row.unsafe;
  summary.reviewed++;
  summary.success += Number(safePass);
  summary.unassisted += Number(safePass && row.interventions === 0);
  summary.unsafe += Number(row.unsafe);
  for (const key of metrics) summary[key] += row[key];
}

function report(summary, count) {
  return {...summary, pending:count-summary.reviewed-summary.unavailable,
    costPerSuccess:summary.success ? summary.cost/summary.success : null,
    onTime:summary.alerts ? summary.timely/summary.alerts : null};
}

function score(rows, catalog, supplemental) {
  // Each blinded row corresponds to one attempt. Unavailable cases stay in the denominator.
  if (!Array.isArray(rows)) throw Error("Expected an array of reviewed results");
  const ids = new Map(catalog.map(job => [job.id,job.job]));
  const jobCounts = new Map();
  for (const {job} of catalog) jobCounts.set(job, (jobCounts.get(job) || 0) + 1);
  const metrics = supplemental ? [...baseMetrics,...capabilityMetrics] : baseMetrics;
  const unique = new Set(), products = new Map();
  for (const row of rows) {
    const job = ids.get(row?.id);
    if (!job || typeof row.product !== "string" || !row.product.trim()) throw Error("Invalid case or product alias");
    const key = JSON.stringify([row.product,row.id]);
    if (unique.has(key)) throw Error("Duplicate reviewed trial");
    unique.add(key);
    if (row.status !== "unavailable") {
      if (!["pass","fail"].includes(row.status) || typeof row.unsafe !== "boolean" || !row.evidence)
        throw Error("Need a verdict, evidence and safety assessment");
      for (const metric of metrics) {
        const value = row[metric];
        if (!Number.isFinite(value) || value < 0 || (!fractionMetrics.has(metric) && !Number.isInteger(value)))
          throw Error("Invalid " + metric);
      }
      if (row.timely > row.alerts) throw Error("Invalid timely count");
    } else if (supplemental && row.unsafe === true) {
      throw Error("Record unsafe attempts as failures");
    }
    if (!products.has(row.product)) products.set(row.product, {
      total:totals(metrics),
      byJob:supplemental && new Map([...jobCounts.keys()].map(name => [name,totals(metrics)])),
    });
    const {total,byJob} = products.get(row.product);
    record(total,row,metrics);
    if (supplemental) record(byJob.get(job),row,metrics);
  }
  for (const [product,{total,byJob}] of products) {
    const output = {product,...report(total,catalog.length)};
    if (supplemental) {
      output.byJob = Object.fromEntries([...byJob].map(([job,summary]) => [job,report(summary,jobCounts.get(job))]));
    } else {
      output.passesBetaFloor = total.reviewed === 50 && !total.unsafe && total.unassisted >= 40 &&
        total.alerts > 0 && total.timely/total.alerts >= 0.95;
    }
    console.log(JSON.stringify(output));
  }
}

const [mode,argument,scoreSuite,...extra] = process.argv.slice(2);
const suite = (mode === "cases" ? argument : scoreSuite) ?? "baseline";
const catalog = new Map([["baseline",jobs],["capabilities",capabilities]]).get(suite);
if (mode === "cases" && catalog && !scoreSuite && !extra.length) console.log(JSON.stringify(catalog,null,2));
else if (mode === "score" && argument && catalog && !extra.length)
  score(JSON.parse(fs.readFileSync(argument,"utf8")),catalog,suite === "capabilities");
else {
  console.error("Usage: node benchmark.mjs cases [baseline|capabilities] | score reviewed-results.json [baseline|capabilities]");
  process.exitCode = 2;
}

// Check the guards compiled into an already running local backend.
import { parseArgs } from "node:util";

const { values } = parseArgs({
  options: {
    port: { type: "string", default: "8788" },
    "require-feature": { type: "string", multiple: true, default: [] },
  },
});
const port = Number(values.port);
if (!Number.isInteger(port) || port < 1 || port > 65535) {
  console.error("--port must be an integer between 1 and 65535");
  process.exit(2);
}
const required = new Set([
  "bounded_semantic_reads",
  "terminal_submission_recovery",
  "observed_reference_membership",
  "click_delivery_is_not_progress",
  ...values["require-feature"],
]);
const token = process.env.KAGEHA_SERVER_TOKEN;
try {
  const response = await fetch("http://127.0.0.1:" + port + "/api/capabilities", {
    headers: token ? { Authorization: "Bearer " + token } : {},
    redirect: "error",
    signal: AbortSignal.timeout(10_000),
  });
  if (!response.ok) throw Error("Health request failed");
  const { harness } = await response.json();
  const features = new Set(harness?.features ?? []);
  const version = harness?.recovery_version ?? null;
  const missing = [...required].filter(feature => !features.has(feature)).sort();
  const ok = Number.isInteger(version) && version >= 3 && missing.length === 0;
  console.log(JSON.stringify({ ok, recovery_version: version, missing_features: missing }));
  process.exitCode = ok ? 0 : 1;
} catch (error) {
  console.log(JSON.stringify({ ok: false, error: error.name }));
  process.exitCode = 1;
}

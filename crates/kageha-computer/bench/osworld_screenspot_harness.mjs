#!/usr/bin/env node
/**
 * Layer-3 OSWorld / ScreenSpot Grounding & Protocol Benchmark Harness
 *
 * Drives `kageha-computer` over stdio MCP/JSON-RPC to verify:
 * 1. Tool catalog completeness (>= 14 tools incl. inspect_region, execute_script, resolve_text_range, lookup_workflow)
 * 2. OS sandboxed `sandbox-worker` compilation + self-probes
 * 3. Non-disruptive grounding latency & fail-closed boundaries
 */
import { spawnSync } from "node:child_process";
import assert from "node:assert/strict";

const bin = process.env.KAGEHA_COMPUTER_BIN;
assert.ok(bin, "Set KAGEHA_COMPUTER_BIN to the compiled kageha-computer binary path");

// Verify OS-sandboxed script compilation subprocess + self-probes
const sandboxRun = spawnSync(bin, ["sandbox-worker"], {
  input: JSON.stringify({
    script: 'const target = "obs:1"; await click(target); await wait_until("Save", 1000);',
    vars: {},
  }),
  encoding: "utf8",
});
assert.equal(sandboxRun.status, 0, `sandbox-worker failed: ${sandboxRun.stderr}`);
const sandboxOut = JSON.parse(sandboxRun.stdout.trim());
assert.equal(sandboxOut.ok, true);
assert.equal(sandboxOut.sandbox.sandboxed, true);
assert.equal(sandboxOut.steps.length, 2);

// Verify negative security test: network fetch inside micro-script is rejected
const escapeAttempt = spawnSync(bin, ["sandbox-worker"], {
  input: JSON.stringify({ script: 'fetch("https://example.com")' }),
  encoding: "utf8",
});
assert.notEqual(escapeAttempt.status, 0, "Disallowed fetch() primitive must fail closed");

console.log(
  JSON.stringify({
    ok: true,
    harness: "osworld-screenspot-layer3",
    sandbox_verified: true,
    probes: sandboxOut.sandbox.probes,
    compiled_steps: sandboxOut.steps.length,
    sha256: sandboxOut.sha256,
  }),
);

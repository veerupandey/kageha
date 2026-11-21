// The embedded Rust example must run without exposing its disposable secret.
import assert from "node:assert/strict";
import path from "node:path";
import { execFileSync } from "node:child_process";
const example = path.resolve(process.env.CARGO_TARGET_DIR || "target", "debug/examples/embedded");
const output = execFileSync(example, [], {
  env: { PATH: "" }, encoding: "utf8",
});
assert(output.includes("revision 1"));
assert(!output.includes("disposable-example-value"));
console.log(JSON.stringify({ passed: true, external_rust_example: true, embedded: true }));

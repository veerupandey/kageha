// Disposable installed composition; no checkout resource, Python or Node on backend PATH.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { spawnSync } from "node:child_process";
import { createHost, fixtureEnv } from "../shared_harness.mjs";

const root = fs.mkdtempSync(path.join(os.tmpdir(), "kageha-installed-"));
const sourceBin = path.resolve(
  process.env.CARGO_TARGET_DIR || "target/migration-acceptance",
  "debug",
);
const bin = path.join(root, "bin");
const resources = path.join(root, "share/kageha");
fs.mkdirSync(bin, { recursive: true });
fs.mkdirSync(path.join(resources, "webui/assets"), { recursive: true });
fs.mkdirSync(path.join(root, "workspace"));
fs.mkdirSync(path.join(root, "empty"));
for (const name of ["kageha", "kageha-loop"])
  fs.copyFileSync(path.join(sourceBin, name), path.join(bin, name));
fs.writeFileSync(
  path.join(resources, "webui/index.html"),
  "<title>Installed Rust fixture</title>",
);
fs.writeFileSync(
  path.join(resources, "webui/assets/app.js"),
  "/* fixture asset */",
);
fs.writeFileSync(path.join(resources, "models.yaml"), "providers: {}\n");
fs.writeFileSync(path.join(root, "private"), "not a resource");
fs.symlinkSync(
  path.join(root, "private"),
  path.join(resources, "webui/assets/escape"),
);
const env = fixtureEnv(root, {
  PATH: path.join(root, "empty"),
});
const doctor = spawnSync(path.join(bin, "kageha"), ["doctor"], {
  cwd: root,
  env,
  encoding: "utf8",
});
assert.equal(doctor.status, 0, doctor.stderr);
assert.equal(JSON.parse(doctor.stdout).ready, true);
const invalid = spawnSync(
  path.join(bin, "kageha"),
  ["doctor", "--resources", path.join(root, "absent")],
  { cwd: root, env, encoding: "utf8" },
);
assert.notEqual(invalid.status, 0);
assert.equal(JSON.parse(invalid.stdout).ready, false);
const host = createHost({
  root, binary: path.join(bin, "kageha"), env,
  args: ["up", "--workspace", path.join(root, "workspace"), "--state-dir", path.join(root, "state"), "--bind", "127.0.0.1:0"],
  tokenFile: path.join(root, "state/server.token"),
});
const { start, stop } = host;
const api = (route, body) => host.api(route, body === undefined ? "GET" : "POST", body);
try {
  await start();
  const initialToken = host.token;
  assert.equal(
    fs.statSync(path.join(root, "state/server.token")).mode & 0o777,
    0o600,
  );
  const login = await fetch(host.base, { redirect: "manual" });
  assert.equal(login.status, 303);
  const page = await fetch(host.base, {
    headers: { Cookie: `kageha_native_session=${host.token}` },
  });
  assert.equal(page.status, 200);
  assert((await page.text()).includes("Installed Rust fixture"));
  assert.equal((await fetch(host.base + "/assets/app.js")).status, 200);
  assert.equal((await fetch(host.base + "/assets/escape")).status, 404);
  const chat = (await api("/api/sessions", {})).session_id;
  assert(chat);
  await stop();
  await start();
  assert.equal(host.token, initialToken);
  assert.equal((await api(`/api/sessions/${chat}`)).session_id, chat);
  console.log(
    JSON.stringify({
      passed: true,
      python_backend: false,
      node_backend: false,
      relocated_installation: true,
      static_webui: true,
      restart_preserves_chat: true,
      resource_escape_denied: true,
    }),
  );
} finally {
  await stop();
}

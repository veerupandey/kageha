# Kageha WebUI recovery tests

These Kane CLI tests cover refreshing Chrome during a streaming reply and
refreshing before allowing or denying a pending tool action. Each case starts
Kageha with a disposable workspace and a scripted local model. The approval
fixture writes one line to a test log whenever the tool executes.

The browser uses a fixture button to trigger a native reload. Kane then uses
Kageha's normal approval dialog. The runner checks the approval ID, the browser
and saved transcripts, and the tool's execution log independently of Kane's
verdict.

## Run

Use Node.js 22 or later, Google Chrome, and a signed-in Kane CLI. From the
repository root, build Kageha and the WebUI if needed:

```sh
cargo build --locked -p kageha-loop -p kageha-runtime-service
npm ci --prefix frontend
npm run build --prefix frontend
```

Run all three cases or name the case to run:

```sh
node crates/kageha-loop/tests/kane/run.mjs
node crates/kageha-loop/tests/kane/run.mjs approval_refresh_deny
```

The runner prints the artifact directory under the Cargo target directory.
Each case writes Kane's log and report, plus a verification JSON file containing
the browser observations and the recorded side effects. Kane can upload its
report and evidence to the TestMu project configured on the machine. The
workspace, model output, and tool data are synthetic.

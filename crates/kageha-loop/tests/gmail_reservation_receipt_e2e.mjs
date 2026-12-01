// Real OAuth, HTTPS Gmail transport, and native route. All data and credentials are disposable.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import fs from "node:fs";
import https from "node:https";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const binary = process.env.KAGEHA_LOOP_BIN;
assert(binary, "Set KAGEHA_LOOP_BIN to the exact native executable");
const root = fs.mkdtempSync(path.join(os.tmpdir(), "gmail-reservation-proof-"));
const bearer = randomUUID();
const route = "/api/integrations/gmail";
const proofRoute = route + "/reservation-receipt";
const ref = "FIXTURE-712AB";
const owner = "owner@example.test";
const other = "other@example.test";
const now = Date.now();
const after = Math.floor(now / 1000) - 60;
const log = path.join(root, "native.log");
const reads = [];
let provider, child, origin, failure, mode = "normal", signalRead, releaseRead;
const auth = "mx.google.com;\r\n dkim=pass header.i=@tbdine.com;\r\n dmarc=pass header.from=tbdine.com";
const checkoutDetails = "Date Thu, Dec 10 Time 7:30 PM Party Size 4 Guests";
const first = "first-disposable-grant";
const second = "second-disposable-grant";
const receiptId = "current-exact-receipt";

function mail(id, { recipient = owner, reference = ref, received = now, subject = "is confirmed",
  body = checkoutDetails, authentication = auth, duplicate = false, labels = ["INBOX"] } = {}) {
  const html = `<p>Confirmation #${reference} for Private Fixture Guest</p><p>${body}</p>
    <a href="https://www.tbdine.com/reply?data=fixture-secret">Chat with Restaurant</a>`;
  const headers = [
    { name: "From", value: "Fixture Kitchen <noreply@tbdine.com>" },
    { name: "To", value: recipient },
    { name: "Subject", value: "Your reservation at Fixture Kitchen " + subject },
    { name: "Authentication-Results", value: authentication },
  ];
  if (duplicate) headers.push({ name: "Authentication-Results", value: auth });
  return { id, labelIds: labels, internalDate: String(received), payload: {
    mimeType: "text/html", headers, body: { data: Buffer.from(html).toString("base64url") },
  } };
}

const exact = mail(receiptId);
const stale = mail("stale-exact", { received: (after - 1) * 1000 });
const wrongRecipient = mail("wrong-recipient", { recipient: other });
const wrongReference = mail("similar-reference", { reference: ref + "-extra" });
const forged = mail("not-aligned", { authentication: "mx.google.com; dkim=pass header.i=@tbdine.com" });
const duplicated = mail("duplicated-header", { duplicate: true });
const trash = mail("trashed-message", { labels: ["TRASH"] });
const cancelled = mail("exact-cancellation", { received: now + 1, subject: "has been cancelled", body: "" });
const incomplete = mail("incomplete-exact", { subject: "has been modified", body: "Time 8:30 PM" });
const caseVariant = mail("case-varied-cancellation", { reference: ref.toLowerCase(), subject: "has been cancelled", body: "" });

async function providerResponse(request, body) {
  const url = new URL(request.url, "https://localhost");
  if (url.pathname === "/token") {
    assert.equal(request.method, "POST");
    const code = new URLSearchParams(body).get("code");
    assert([first, second].includes(code));
    return { access_token: code, refresh_token: "refresh-" + code, expires_in: 3600,
      scope: "https://www.googleapis.com/auth/gmail.readonly openid" };
  }
  assert.equal(request.method, "GET");
  const token = request.headers.authorization?.replace(/^Bearer /, "");
  assert([first, second].includes(token));
  const email = token === first ? owner : other;
  if (url.pathname === "/profile") return { emailAddress: email };
  if (url.pathname === "/identity") return { sub: token, email, email_verified: true };
  reads.push({ token, path: url.pathname, query: url.searchParams.get("q") });
  if (url.pathname === "/messages") {
    const query = url.searchParams.get("q");
    assert.equal(token, first, "A rotated account must not be searched for the saved receipt");
    if (mode === "legacy") {
      assert.equal(query, "from:noreply@tbdine.com subject:reservation newer_than:90d -in:trash -in:spam");
      return { messages: [exact, stale].map(({ id }) => ({ id })) };
    }
    assert.equal(query, `from:noreply@tbdine.com to:${owner} subject:reservation after:${after} "${ref}" -in:trash -in:spam`);
    assert.equal(url.searchParams.get("maxResults"), "10");
    const candidates = mode === "normal" ? [exact, stale, wrongRecipient, wrongReference, forged, duplicated, trash]
      : mode === "cancelled" ? [exact, cancelled]
      : mode === "case-varied" ? [exact, caseVariant]
      : mode === "incomplete" ? [exact, incomplete] : [exact];
    return { messages: candidates.map(({ id }) => ({ id })),
      ...(mode === "partial" && { nextPageToken: "more" }) };
  }
  assert.equal(token, first, "A rotated mailbox must not supply the original receipt");
  const message = [exact, stale, wrongRecipient, wrongReference, forged, duplicated, trash, cancelled, incomplete, caseVariant]
    .find(({ id }) => url.pathname === "/messages/" + id);
  assert(message);
  if (mode === "rotate") {
    signalRead();
    await new Promise(resolve => { releaseRead = resolve; });
  }
  return message;
}

async function jsonResponse(endpoint, body, method = body === undefined ? "GET" : "POST", headers = {}) {
  const response = await fetch(origin + endpoint, {
    method, headers: { authorization: "Bearer " + bearer, "content-type": "application/json", ...headers },
    body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(15_000),
  });
  const text = await response.text();
  return { status: response.status, value: response.headers.get("content-type")?.includes("application/json")
    ? JSON.parse(text) : null };
}

async function ok(...args) {
  const result = await jsonResponse(...args);
  assert.equal(result.status, 200, JSON.stringify(result));
  return result.value;
}

async function authorize(code, email, proxy) {
  const { authorization_url } = await ok(route + "/connect", {});
  const authorization = new URL(authorization_url);
  assert.equal(authorization.origin, proxy);
  await ok(route + "/callback?" + new URLSearchParams({ state: authorization.searchParams.get("state"), code }));
  await ok(route + "/access", { agents: ["main"] }, "PUT");
  assert.equal((await ok(route)).email, email);
}

try {
  const keyPath = path.join(root, "key.pem"), certPath = path.join(root, "cert.pem");
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
    "-addext", "basicConstraints=critical,CA:FALSE",
    "-keyout", keyPath, "-out", certPath], { stdio: "ignore" });
  provider = https.createServer({ key: fs.readFileSync(keyPath), cert: fs.readFileSync(certPath) }, async (request, response) => {
    try {
      const parts = [];
      for await (const part of request) parts.push(part);
      const value = await providerResponse(request, Buffer.concat(parts).toString());
      response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(value));
    } catch (error) {
      failure = error;
      response.writeHead(500).end();
    }
  }).listen(0, "127.0.0.1");
  await once(provider, "listening");
  const proxy = "https://localhost:" + provider.address().port;
  const workspace = path.join(root, "workspace");
  fs.mkdirSync(workspace);
  const fd = fs.openSync(log, "a", 0o600);
  try {
    child = spawn(binary, ["serve", workspace, path.join(root, "state"), "127.0.0.1:0"], {
      env: { ...credentialFixture(root), ...isolatedModelFixture(root),
        KAGEHA_LEGACY_SESSIONS_DIR: path.join(root, "legacy"), KAGEHA_SERVER_TOKEN: bearer,
        KAGEHA_CA_BUNDLE: certPath, KAGEHA_OAUTH_GMAIL_AUTHORIZE_URL: proxy + "/authorize",
        KAGEHA_OAUTH_GMAIL_TOKEN_URL: proxy + "/token", KAGEHA_OAUTH_GMAIL_PROFILE_URL: proxy + "/profile",
        KAGEHA_OAUTH_GMAIL_API_URL: proxy, KAGEHA_GMAIL_IDENTITY_URL: proxy + "/identity",
      }, stdio: ["ignore", fd, fd],
    });
  } finally { fs.closeSync(fd); }
  for (let i = 0; i < 400 && !origin; i++) {
    assert.equal(child.exitCode, null);
    const address = fs.readFileSync(log, "utf8").match(/listening on (\S+)/)?.[1];
    if (address) origin = "http://" + address;
    else await delay(25);
  }
  assert(origin);
  await ok(route + "/setup", { client_id: "fixture-client", redirect_uri: origin + route + "/callback" }, "PUT");
  await authorize(first, owner, proxy);
  const input = { reference: ref, after };

  if (process.env.EXPECT_LEGACY_RESERVATION_MAIL === "1") {
    assert.equal((await jsonResponse(proofRoute, input)).status, 404);
    mode = "legacy";
    const previous = await ok(route + "/reservation-mail", {});
    assert.deepEqual(previous.messages.map(row => row.id), [exact.id, stale.id]);
    assert(previous.messages.every(row => row.payload.body.data));
    console.log(JSON.stringify({ legacyRouteReturnedFullBodies: true, exactRouteUnavailable: true }));
  } else {
    const login = await fetch(origin + "/login", { method: "POST", redirect: "manual",
      body: new URLSearchParams({ token: bearer }) });
    assert.equal(login.status, 303);
    const cookie = login.headers.get("set-cookie").split(";")[0];
    assert.equal((await jsonResponse(proofRoute, input, "POST", { authorization: "", cookie })).status, 403);
    assert.equal((await jsonResponse(proofRoute, { ...input, reference: ref + "\" " })).status, 400);
    assert.equal(reads.length, 0);
    const reply = await ok(proofRoute, input);
    assert.equal(reply.complete, true);
    assert(reply.authorizationId);
    assert.deepEqual(reply.messages, [{ id: receiptId, received: now, vendor: "Fixture Kitchen", reference: ref,
      status: "confirmed", date: "Thu, Dec 10", clock: "7:30 PM", guests: 4 }]);
    const pinned = { ...input, authorizationId: reply.authorizationId };
    assert.equal((await jsonResponse(proofRoute, { ...pinned, authorizationId: "different-grant" })).status, 409);

    mode = "cancelled";
    const revised = await ok(proofRoute, pinned);
    assert.equal(revised.complete, true);
    assert.deepEqual(revised.messages.map(message => [message.status, message.date]),
      [["confirmed", "Thu, Dec 10"], ["cancelled", null]]);

    mode = "incomplete";
    assert.equal((await ok(proofRoute, pinned)).complete, false);
    mode = "case-varied";
    assert.equal((await ok(proofRoute, pinned)).complete, false);
    mode = "partial";
    const detailCount = reads.filter(read => read.path.startsWith("/messages/")).length;
    const partial = await ok(proofRoute, pinned);
    assert.equal(partial.complete, false);
    assert.deepEqual(partial.messages, []);
    assert.equal(reads.filter(read => read.path.startsWith("/messages/")).length, detailCount);

    mode = "rotate";
    const started = new Promise(resolve => { signalRead = resolve; });
    const pending = jsonResponse(proofRoute, pinned);
    await Promise.race([started, delay(5000, undefined, { ref: false }).then(() => assert.fail("The exact Gmail detail request never arrived"))]);
    await ok(route, undefined, "DELETE");
    await authorize(second, other, proxy);
    releaseRead();
    const rotated = await pending;
    assert.equal(rotated.status, 409);
    assert.equal((await jsonResponse(proofRoute, pinned)).status, 409);
    assert(reads.every(read => read.token === first));
    console.log(JSON.stringify({ realNativeOAuth: true, privateBearerOnly: true,
      oneExactCurrentReceipt: true, noRawFields: true, cancellationRecognized: true,
      incompleteHeld: true, caseVariantHeld: true, oldAuthorizationRejected: true,
      inFlightRotationDiscarded: true, mailboxWrites: 0 }));
  }
  assert.ifError(failure);
} catch (error) {
  if (fs.existsSync(log)) console.error(fs.readFileSync(log, "utf8").slice(-1800));
  throw error;
} finally {
  releaseRead?.();
  if (child && child.exitCode === null && child.signalCode === null) {
    const exited = once(child, "exit");
    child.kill();
    await exited;
  }
  provider?.closeAllConnections();
  if (provider) await new Promise(resolve => provider.close(resolve));
  fs.rmSync(root, { recursive: true, force: true });
}

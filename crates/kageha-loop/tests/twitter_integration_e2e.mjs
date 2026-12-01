// Disposable OAuth and model fixtures. Uses only loopback providers and a test vault.
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { spawn, execFileSync } from "node:child_process";
import http from "node:http";
import https from "node:https";
import { credentialFixture } from "./credential_fixture.mjs";
import { isolatedModelFixture } from "./isolated_model_fixture.mjs";

const root = fs.mkdtempSync("/tmp/kageha-twitter-e2e-");
const token = "fixture-kageha-twitter-authorization-key";
const callback = "/api/integrations/twitter/callback";
const integration = "/api/integrations/twitter";
const client = "fixture-client-id";
const secret = "fixture-client-secret";
const scope = "tweet.read users.read offline.access";
const requests = [];
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
execFileSync("/usr/bin/openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
  "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost",
  "-keyout", path.join(root, "key.pem"), "-out", path.join(root, "cert.pem")], {stdio:"ignore"});
const provider = https.createServer({key:fs.readFileSync(path.join(root,"key.pem")),
  cert:fs.readFileSync(path.join(root,"cert.pem"))}, async (req, res) => {
  const url = new URL(req.url, "https://localhost");
  res.setHeader("Content-Type", "application/json");
  function respond(status, body) { res.writeHead(status); res.end(JSON.stringify(body)); }
  try {
    if (url.pathname === "/2/oauth2/token") {
      assert.equal(req.method, "POST");
      let body = ""; for await (const chunk of req) body += chunk;
      const form = new URLSearchParams(body);
      const grant = form.get("grant_type");
      const code = form.get("code");
      assert.equal(form.has("client_secret"), false);
      if (code === "native") {
        assert.equal(form.get("client_id"), client);
        assert.equal(req.headers.authorization, undefined);
      } else {
        assert.equal(req.headers.authorization, "Basic " + Buffer.from(client+":"+secret).toString("base64"));
        assert.equal(form.has("client_id"), false);
      }
      requests.push(grant === "refresh_token" ? "refresh" : code);
      if (grant === "refresh_token") {
        assert.equal(form.get("refresh_token"), "fixture-refresh");
        return respond(200, {access_token:"fixture-refreshed",refresh_token:"fixture-rotated",token_type:"bearer",expires_in:7200,scope});
      }
      assert.equal(grant, "authorization_code");
      assert(form.get("code_verifier")?.length >= 43);
      if (code === "expired") return respond(400, {error:"invalid_grant"});
      return respond(200, {access_token:`fixture-${code}`,refresh_token:"fixture-refresh",
        token_type:"bearer",expires_in:code === "web" ? 1 : 7200,scope});
    }
    assert.equal(req.method, "GET");
    requests.push(url.pathname);
    if (url.pathname === "/2/users/me") {
      if (req.headers.authorization === "Bearer fixture-no-credits") return respond(402, {});
      return respond(200, {data:{id:"101",username:"fixture_user",name:"Fixture User"}});
    }
    if (url.pathname === "/2/tweets/search/recent") {
      assert.equal(req.headers.authorization, "Bearer fixture-refreshed");
      assert.equal(url.searchParams.get("query"), "from:fixture_user (demo OR fixture)");
      assert.equal(url.searchParams.get("max_results"), "10");
      return respond(200, {data:[{id:"501",text:"A verified fixture post."}],meta:{result_count:1}});
    }
    return respond(404, {});
  } catch (error) {
    console.error(error.message);
    return respond(500, {});
  }
});
const model = http.createServer(async (req, res) => {
  let body = ""; for await (const chunk of req) body += chunk;
  const input = JSON.parse(body);
  const result = input.messages.find(message => message.role === "tool");
  const specs = input.tools ?? [];
  let message;
  if (!specs.length) message = {role:"assistant",content:'{"lessons":[]}'};
  else if (result) {
    assert.equal(JSON.parse(result.content).data[0].id, "501");
    assert(!result.content.includes("fixture-refreshed"));
    message = {role:"assistant",content:"Read an X fixture post."};
  } else {
    assert(specs.find(tool => tool.function.name === "integration_read").function.parameters.properties.integration.enum.includes("twitter"));
    message = {role:"assistant",content:null,tool_calls:[{id:"read-x",type:"function",function:{name:"integration_read",
      arguments:JSON.stringify({integration:"twitter",operation:"search",query:"from:fixture_user (demo OR fixture)"})}}]};
  }
  res.setHeader("Content-Type","application/json");
  res.end(JSON.stringify({choices:[{message}]}));
});
let child;
try {
  await Promise.all([provider, model].map(s=>new Promise(resolve=>s.listen(0,"127.0.0.1",resolve))));
  fs.mkdirSync(path.join(root,"workspace"));
  const log = path.join(root,"host.log"), fd = fs.openSync(log,"a");
  const origin = `https://localhost:${provider.address().port}`;
  child = spawn(process.env.KAGEHA_LOOP_BIN || "target/debug/kageha-loop",
    ["serve",path.join(root,"workspace"),path.join(root,"state"),"127.0.0.1:0"],
    {env:{PATH:"/usr/bin:/bin",...credentialFixture(root),...isolatedModelFixture(root),KAGEHA_MODEL:"fixture",
      KAGEHA_SERVER_TOKEN:token,KAGEHA_PROVIDER_URL:`http://127.0.0.1:${model.address().port}/v1/chat/completions`,
      KAGEHA_CA_BUNDLE:path.join(root,"cert.pem"),KAGEHA_OAUTH_TWITTER_API_URL:origin+"/2",
      KAGEHA_OAUTH_TWITTER_TOKEN_URL:origin+"/2/oauth2/token",KAGEHA_OAUTH_TWITTER_PROFILE_URL:origin+"/2/users/me"},
      stdio:["ignore",fd,fd]});
  fs.closeSync(fd);
  let address;
  for (let i=0; i<200 && !address; i++) {
    if (child.exitCode !== null) throw Error(fs.readFileSync(log,"utf8"));
    address = fs.readFileSync(log,"utf8").match(/listening on ([^\s]+)/)?.[1];
    if (!address) await sleep(50);
  }
  assert(address, "Fixture server did not start");
  const base = `http://${address}`;
  async function call(route, method="GET", body, expected=200) {
    const response = await fetch(base+route,{method,headers:{Authorization:"Bearer "+token,"Content-Type":"application/json"},
      body:body ? JSON.stringify(body) : undefined,signal:AbortSignal.timeout(30_000)});
    const data = await response.json();
    assert.equal(response.status,expected,JSON.stringify(data));
    return data;
  }
  async function setup(revision, fields={}, expected=200) {
    return call(integration+"/setup","PUT",{client_id:client,redirect_uri:base+callback,expected_revision:revision,...fields},expected);
  }
  async function authorize(code, expected=200) {
    const grant = await call(integration+"/connect","POST",{});
    const login = new URL(grant.authorization_url);
    assert.equal(login.origin,"https://x.com");
    assert.equal(login.searchParams.get("code_challenge_method"),"S256");
    assert.equal(login.searchParams.get("scope"),scope);
    assert.equal(login.searchParams.has("client_secret"),false);
    assert((await call(integration)).pending);
    return call(callback+"?code="+code+"&state="+encodeURIComponent(login.searchParams.get("state")),"GET",undefined,expected);
  }
  assert((await call("/api/extensions/settings")).extensions.some(extension=>extension.id==="twitter" && !extension.enabled));
  assert.equal((await call(integration)).connected,false);
  const config = await setup(0);
  await setup(0,{},409);
  await authorize("native");
  assert.equal((await call(integration)).login,"fixture_user");
  const confidential = await setup(config.revision,{client_secret:secret});
  assert.equal(confidential.secret_configured,true);
  assert(!JSON.stringify(confidential).includes(secret));
  await authorize("expired",502);
  assert.equal((await call(integration)).connected,true);
  assert((await call(integration)).authorization_error.includes("invalid_grant"));
  await authorize("no-credits",502);
  assert.equal((await call(integration)).connected,true);
  assert((await call(integration)).authorization_error.includes("API credits"));
  await authorize("web");
  assert.equal((await call(integration)).pending,false);
  assert.equal((await call(integration)).authorization_error,null);
  const chat = await call("/api/sessions","POST",{});
  const result = await call("/api/chat/send","POST",{session_id:chat.session_id,client_request_id:"read-twitter",message:"Read X fixture posts."});
  assert.equal(result.status,"success");
  assert.equal(result.message,"Read an X fixture post.");
  assert.deepEqual(requests,["native","/2/users/me","expired","no-credits","/2/users/me","web","/2/users/me","refresh","/2/tweets/search/recent"]);
  await call(integration,"DELETE");
  assert.equal((await call(integration)).connected,false);
  console.log("X OAuth, refresh, stale settings, failed replacement, and agent search verified.");
} finally {
  if (child?.exitCode === null) child.kill("SIGTERM");
  for (const server of [provider,model]) { server.closeAllConnections(); await new Promise(resolve=>server.close(resolve)); }
}

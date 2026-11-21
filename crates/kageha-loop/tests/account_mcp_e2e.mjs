// Exercise protected verification codes through either MCP mailbox transport.
// Configure absolute paths: KAGEHA_LOOP_BIN and KAGEHA_BROWSER_BIN; no real accounts are used.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import http from 'node:http';
import https from 'node:https';
import crypto from 'node:crypto';
import {execFileSync} from 'node:child_process';
import { pause as sleep, until as waitUntil, spawnLogged, requestJson, listen, closeServer, fixtureEnv } from './shared_harness.mjs';

const app=process.env.KAGEHA_LOOP_BIN,browser=process.env.KAGEHA_BROWSER_BIN;
assert(app&&browser,'Set KAGEHA_LOOP_BIN and KAGEHA_BROWSER_BIN');
const outlook = process.argv[2] === '--outlook';
assert(process.argv.length === 2 || (process.argv.length === 3 && outlook), 'Usage: account_mcp_e2e.mjs [--outlook]');
const root=fs.mkdtempSync('/tmp/kageha-account-e2e-'), children=[], token='account-fixture-authentication-token-123456';
const key=root+'/vault.key';fs.writeFileSync(key,crypto.randomBytes(32),{mode:0o600});
const until = (fn, ms = 45000) => waitUntil(fn, ms, { retry: true, interval: 50 });
const start = (bin, args, env) => spawnLogged(root, children, bin, args, fixtureEnv(root, env));
execFileSync('/usr/bin/openssl',['req','-x509','-newkey','rsa:2048','-nodes','-keyout',root+'/key','-out',root+'/cert','-subj','/CN=localhost','-addext','subjectAltName=IP:127.0.0.1','-days','1'],{stdio:'ignore'});
const spki=execFileSync('/bin/sh',['-c','openssl x509 -in "$1" -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | openssl base64','fixture',root+'/cert'],{encoding:'utf8'}).trim();
const chrome=process.env.KAGEHA_TEST_CHROMIUM||'/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const wrapper=root+'/chromium';fs.writeFileSync(wrapper,`#!/bin/sh\nexec '${chrome.replaceAll("'","'\\''")}' --ignore-certificate-errors-spki-list=${spki} "$@"\n`,{mode:0o700});
const signupCode='736584',resetCode='946278',account='fixture@example.test';
let currentPassword=null,signupPassword=null,resetPassword=null,currentCode=null,currentSent=0,siteOrigin='',attempts=[],logins=[],models=[],otpReceipts=[],passed=false;
const site=https.createServer({key:fs.readFileSync(root+'/key'),cert:fs.readFileSync(root+'/cert')},async(req,res)=>{
 const url=new URL(req.url,siteOrigin||'https://localhost');
 if(url.pathname==='/send-code'){currentCode=url.searchParams.get('mode')==='signup'?signupCode:resetCode;currentSent=Date.now();res.end('sent');return}
 if(url.pathname==='/submit'){
  let raw='';for await(const b of req)raw+=b;const body=JSON.parse(raw);
  const ok=body.code===currentCode&&body.password===body.confirm&&body.password.length>=28&&
    (body.mode==='signup'?!currentPassword:body.password!==currentPassword);
  attempts.push({mode:body.mode,ok});
  if(ok){currentPassword=body.password;if(body.mode==='signup')signupPassword=body.password;else resetPassword=body.password;currentCode=null}
  res.setHeader('Content-Type','application/json');res.end(JSON.stringify({ok}));return;
 }
 if(url.pathname==='/login'){
  let raw='';for await(const b of req)raw+=b;const body=JSON.parse(raw);const ok=body.password===currentPassword;logins.push(ok);res.end(JSON.stringify({ok}));return;
 }
 if(url.pathname==='/signin'){res.setHeader('Content-Type','text/html');res.end(`<!doctype html><title>Sign in</title><label>Password<input type="password" id="first" aria-label="New Password"></label><button id="save" onclick="signin()">Submit</button><p id="result"></p><script>async function signin(){let r=await fetch('/login',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({password:first.value})});result.textContent=(await r.json()).ok?'Signed in':'Rejected'}</script>`);return}
 const mode=url.pathname==='/signup'?'signup':'reset';
 res.setHeader('Content-Type','text/html');res.end(`<!doctype html><title>Account ${mode}</title>
 <label>New Password<input type="password" id="first" aria-label="New Password"></label>
 <label>Confirm Password<input type="password" id="second" aria-label="Confirm Password"></label>
 <p>We will email you from security@vendor.test.</p><label>Verification Code<input type="text" id="code" aria-label="Verification Code"></label>
 <button id="send" onclick="fetch('/send-code?mode=${mode}')">Send code</button><button id="save" onclick="save()">Submit</button><p id="result"></p>
 <script>async function save(){let r=await fetch('/submit',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({mode:'${mode}',password:first.value,confirm:second.value,code:code.value})});result.textContent=(await r.json()).ok?'Account ready':'Rejected'}</script>`);
});
await listen(site);siteOrigin=`https://127.0.0.1:${site.address().port}`;
// The HTTP transport supplies a protected MCP tool directly.
async function mcpMailbox(req, res) {
 let data='';for await(const b of req)data+=b;
 const message=JSON.parse(data); if(message.id===undefined){res.statusCode=202;res.end();return}
 let result;
 if(message.method==='initialize')result={protocolVersion:'2024-11-05',capabilities:{tools:{}},serverInfo:{name:'private-mail',version:'1'}};
 else if(message.method==='tools/list')result={tools:[{name:'verification_mail',description:'Protected verification mailbox',inputSchema:{type:'object'}}]};
 else if(message.method==='tools/call'){
  assert.equal(message.params.name,'verification_mail');
  result={structuredContent:{complete:true,messages:currentCode?[{sender:'security@vendor.test',recipient:account,received_ms:currentSent,authentication:{dmarc:'pass',aligned_domain:'vendor.test'},text:`Your code is ${currentCode}`}]:[]}};
 } else throw Error('unexpected MCP method');
 res.setHeader('Content-Type','application/json');res.end(JSON.stringify({jsonrpc:'2.0',id:message.id,result}));
}

// The Outlook transport runs the real MCP adapter with a local Graph API.
const graphToken = 'graph-fixture-token';
const graphAuthserv = 'trusted.mail.test';
function graphMailbox(req, res) {
  assert.equal(req.headers.authorization, `Bearer ${graphToken}`);
  const url = new URL(req.url, 'http://127.0.0.1');
  const receivedDateTime = new Date(currentSent).toISOString();
  res.setHeader('Content-Type', 'application/json');
  if (url.pathname === '/v1.0/me/messages') {
    res.end(JSON.stringify({ value: currentCode ? [{ id: 'message1', receivedDateTime }] : [] }));
  } else if (url.pathname === '/v1.0/me/messages/message1') {
    res.end(JSON.stringify({
      from: { emailAddress: { address: 'security@vendor.test' } },
      toRecipients: [{ emailAddress: { address: account } }],
      receivedDateTime,
      internetMessageHeaders: [{
        name: 'Authentication-Results',
        value: `${graphAuthserv}; spf=pass; dmarc=pass action=none header.from=vendor.test`,
      }],
      body: { contentType: 'text', content: `Your code is ${currentCode}` },
    }));
  } else {
    res.statusCode = 404;
    res.end('{}');
  }
}

const mail = http.createServer(outlook ? graphMailbox : mcpMailbox);
await new Promise(resolve => mail.listen(0, '127.0.0.1', resolve));
const mailBase = `http://127.0.0.1:${mail.address().port}`;
const mailbox = outlook ? {
  transport: 'stdio',
  command: process.execPath,
  args: [path.resolve('crates/kageha-loop/tests/outlook_graph_mcp_fixture.mjs')],
  env: {
    KAGEHA_GRAPH_FIXTURE_URL: mailBase,
    KAGEHA_GRAPH_ACCESS_TOKEN: graphToken,
    KAGEHA_GRAPH_TRUSTED_AUTHSERV_ID: graphAuthserv,
  },
} : { transport: 'http', url: mailBase };
let modelCalls=0;
const model=http.createServer(async(req,res)=>{
 let raw='';for await(const b of req)raw+=b;models.push(raw);const payload=JSON.parse(raw);modelCalls++;
 const userIndex=payload.messages.findLastIndex(m=>m.role==='user'&&!String(m.content||'').startsWith('[meter]'));const intent=payload.messages[userIndex].content;
 const afterUser=payload.messages.slice(userIndex+1);const toolResults=afterUser.filter(m=>m.role==='tool');const last=toolResults.at(-1);let call,answer='';
 if(last){
  const prevMsg=afterUser.findLast(m=>m.role==='assistant'&&m.tool_calls?.length);
  const prevCall=prevMsg?.tool_calls?.[0]?.function;
  const wasObserve=prevCall?.name==='browser'&&JSON.parse(prevCall.arguments||'{}').action==='observe';
  if(wasObserve&&/^(first|confirm|code|send|submit)/.test(intent)){
   const snap=JSON.parse(last.content);const [action,ref]=intent.split(' ');
   const label=action==='first'?'New Password':action==='confirm'?'Confirm Password':action==='code'?'Verification Code':action==='send'?'Send code':'Submit';
   const controls=snap.elements||snap.controls||[];
   const target=controls.find(c=>(c.name||c.label||c.text)===label);assert(target,JSON.stringify(snap));
   if(action==='first'||action==='confirm')call={name:'browser_secret',arguments:{operation:'fill_credential',target:target.ref,credential:ref}};
   else if(action==='code')call={name:'browser_secret',arguments:{operation:'fill_email_code',target:target.ref,sender:'security@vendor.test',recipient:account,attempt_id:ref,mailbox:'mcp:mail'}};
   else call={name:'browser',arguments:{action:'run',input:{click:target.ref}}};
  }else answer=last.content;
 }else if(/^(first|confirm|code|send|submit)( |$)/.test(intent))call={name:'browser',arguments:{action:'observe'}};
 else if(intent.startsWith('open '))call={name:'browser',arguments:{action:'tab',tab_op:'open',url:siteOrigin+'/'+intent.slice(5)}};
 else if(intent==='start')call={name:'browser_secret',arguments:{operation:'email_code_start'}};
 else if(intent==='credential')call={name:'browser_secret',arguments:{operation:'credential_get',account}};
 else if(intent==='rotate')call={name:'browser_secret',arguments:{operation:'stage_rotation',account}};
 else if(intent.startsWith('commit '))call={name:'browser_secret',arguments:{operation:'commit_rotation',account,credential:intent.slice(7)}};
 else if(intent==='inspect')call={name:'browser',arguments:{action:'run',js:"document.querySelector('#result')?.textContent||''"}};
 else call={name:'browser',arguments:{action:'observe'}};
 const message=call?{role:'assistant',content:null,tool_calls:[{id:`call-${modelCalls}`,type:'function',function:{name:call.name,arguments:JSON.stringify(call.arguments)}}]}:{role:'assistant',content:answer};
 res.setHeader('Content-Type','application/json');res.end(JSON.stringify({choices:[{message}]}));
});await listen(model);
let base,chat;
async function api(route, body, method) {
 return (await requestJson(base, token, route, { method: method || (body ? 'POST' : 'GET'), body, timeout: 45000 })).data;
}
async function turn(message){let done=false;const result=api('/api/chat/send',{session_id:chat,client_request_id:'fixture-'+crypto.randomUUID(),message}).finally(()=>done=true);result.catch(()=>{});await until(async()=>{if(done)return true;const s=await api('/api/sessions/'+chat);if(s.pending_approval)await api('/api/approvals',{approval_id:s.pending_approval.approval_id,approved:true});return done});await result;const s=await api('/api/sessions/'+chat);const answer=s.messages.filter(m=>m.role==='assistant').at(-1).text;return JSON.parse(answer)}
try{
 fs.mkdirSync(root+'/workspace');const state=root+'/browser';fs.mkdirSync(state,{mode:0o700});
 start(browser,['--state-dir',state,'--instance-id','account-fixture','--application-id','account-fixture','--chromium',wrapper,'--standalone','on'],{...process.env,KAGEHA_BROWSER_CREDENTIAL_DIR:root+'/vault',KAGEHA_BROWSER_CREDENTIAL_KEY_FILE:key,KAGEHA_CREDENTIAL_KEY_FILE:key});await until(()=>fs.existsSync(state+'/daemon.json'));
 const env={HOME:root,PATH:'/usr/bin:/bin',KAGEHA_BROWSER_CREDENTIAL_DIR:root+'/vault',KAGEHA_BROWSER_CREDENTIAL_KEY_FILE:key,KAGEHA_CREDENTIAL_KEY_FILE:key,KAGEHA_SERVER_TOKEN:token,KAGEHA_MODEL:'fixture',KAGEHA_PROVIDER_URL:`http://127.0.0.1:${model.address().port}/v1/chat/completions`,KAGEHA_BROWSER_STATE_DIR:state,CURL_CA_BUNDLE:root+'/cert',KAGEHA_OAUTH_GMAIL_AUTHORIZE_URL:mailBase+'/authorize',KAGEHA_OAUTH_GMAIL_TOKEN_URL:mailBase+'/oauth/token',KAGEHA_OAUTH_GMAIL_PROFILE_URL:mailBase+'/profile',KAGEHA_OAUTH_GMAIL_API_URL:mailBase};
 const log=start(app,['serve',root+'/workspace',root+'/state','127.0.0.1:0'],env);base=await until(()=>{const m=fs.readFileSync(log,'utf8').match(/listening on ([^\s]+)/);return m&&'http://'+m[1]});
 chat=(await api('/api/sessions',{})).session_id;
 const saved=await api('/api/mcp',{name:'mail',...mailbox,enabled:true,read_only_tools:['verification_mail'],verification_mail_tool:'verification_mail'});
 const configured=await api('/api/mcp');assert(configured.servers.some(v=>v.name==='mail'&&v.verification_mail_tool==='verification_mail'));assert(saved.ok);
 await turn('open signup');const signupAttempt=await turn('start');await turn('send');const created=await turn('credential');const old=created.credential;assert(old,JSON.stringify(created));
 for(const field of ['first','confirm'])assert.equal((await turn(field+' '+old)).filled,true);
 {const filled=await turn('code '+signupAttempt.attempt_id);assert.equal(filled.filled,true,JSON.stringify(filled))};await turn('submit');await until(()=>attempts.length===1);assert.equal(attempts[0].ok,true);assert(signupPassword);
 await turn('open reset');const resetAttempt=await turn('start');await turn('send');const candidate=await turn('rotate');const replacement=candidate.credential;assert(replacement&&replacement!==old,JSON.stringify(candidate));
 // Failure before verification must not change the credential or the site's password.
 for(const field of ['first','confirm'])assert.equal((await turn(field+' '+replacement)).filled,true);
 await turn('submit');await until(()=>attempts.length===2);assert.equal(attempts[1].ok,false);assert.equal((await turn('credential')).credential,old);assert.equal(currentPassword,signupPassword);
 await turn('open signin');assert.equal((await turn('first '+old)).filled,true);await turn('submit');await until(()=>logins.length===1);assert.equal(logins[0],true);
 await turn('open reset');const retryAttempt=await turn('start');await turn('send');for(const field of ['first','confirm'])assert.equal((await turn(field+' '+replacement)).filled,true);
 {const filled=await turn('code '+retryAttempt.attempt_id);assert.equal(filled.filled,true,JSON.stringify(filled))};await turn('submit');await until(()=>attempts.length===3);assert.equal(attempts[2].ok,true);assert.notEqual(resetPassword,signupPassword);
 // Until confirmation is explicitly committed, the canonical credential remains old even if the remote outcome is uncertain.
 assert.equal((await turn('credential')).credential,old);
 await turn('open signin');assert.equal((await turn('first '+old)).filled,true);await turn('submit');await until(()=>logins.length===2);assert.equal(logins[1],false);
 const promoted=await turn('commit '+replacement);assert.equal(promoted.committed,true);assert.equal((await turn('credential')).credential,old);
 assert.equal((await turn('first '+old)).filled,true);await turn('submit');await until(()=>logins.length===3);assert.equal(logins[2],true);
 const stored=await api('/api/sessions/'+chat);const leaks=[signupCode,resetCode,signupPassword,resetPassword];
 for(const [index,secret] of leaks.entries()){assert(!JSON.stringify(stored).includes(secret),`secret ${index} in session`);for(const [n,request] of models.entries()){const at=request.indexOf(secret);if(at>=0){const excerpt=request.slice(Math.max(0,at-150),at+secret.length+150).replaceAll(secret,'<redacted>');throw Error(`secret ${index} in model request ${n}: ${excerpt}`)}}}
 // The app state, browser state and process logs are all potential durable leak paths.
 function scan(dir){for(const entry of fs.readdirSync(dir,{withFileTypes:true})){const name=path.join(dir,entry.name);if(entry.isDirectory()){if(!['chromium','Default','Cache','Code Cache'].includes(entry.name))scan(name)}else if(entry.isFile()&&fs.statSync(name).size<32*1024*1024){const bytes=fs.readFileSync(name);for(const secret of leaks)assert(!bytes.includes(secret),`secret in ${name}`)}}}
 scan(root+'/state');scan(root+'/workspace');scan(root+'/browser');for(const file of fs.readdirSync(root).filter(x=>x.endsWith('.log'))){const text=fs.readFileSync(path.join(root,file),'utf8');for(const secret of leaks)assert(!text.includes(secret),`secret in ${file}`)}
 passed=true;console.log(JSON.stringify({signup:true,failed_reset_preserved_old:true,reset:true,credential_service:credentialService,verification_codes_protected:true,mailbox:outlook?'outlook-graph-mcp':'configured-mcp',model_calls:modelCalls}));
}finally{
 if(!passed){console.error(JSON.stringify({modelCalls,attempts,fixture:root}));for(const file of fs.readdirSync(root).filter(name=>name.endsWith('.log')))console.error(file,fs.readFileSync(path.join(root,file),'utf8').slice(-2000))}
 for(const child of children.toReversed())child.kill('SIGTERM');await sleep(200);for(const child of children)if(child.exitCode===null&&child.signalCode===null)child.kill('SIGKILL');
 await Promise.all([site,mail,model].map(closeServer));fs.rmSync(root,{recursive:true,force:true});
}

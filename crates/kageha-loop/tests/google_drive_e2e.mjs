// Native Drive OAuth, granted read, and revocation against disposable HTTPS fixture.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import https from 'node:https';
import http from 'node:http';
import crypto from 'node:crypto';
import {spawn,execFileSync} from 'node:child_process';
const app=process.env.KAGEHA_LOOP_BIN;
assert(app,'Set KAGEHA_LOOP_BIN to an absolute path');
const root=fs.mkdtempSync('/tmp/kageha-drive-e2e-');
const key=root+'/vault.key';fs.writeFileSync(key,crypto.randomBytes(32),{mode:0o600});
execFileSync('/usr/bin/openssl',['req','-x509','-newkey','rsa:2048','-nodes','-keyout',root+'/key','-out',root+'/cert','-subj','/CN=localhost','-addext','subjectAltName=IP:127.0.0.1','-days','1'],{stdio:'ignore'});
const token='drive-test-server-token-123456789';
const scopeRoot='https://www.googleapis.com/auth/';
const metadataScope=scopeRoot+'drive.metadata.readonly', contentScope=scopeRoot+'drive.readonly';
const documentText='The signed delivery date is 2026-12-07. Reference word: sunstone.';
const capturedText='Reference word for the uploaded file: quartz.';
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function until(f,ms=45000){const end=Date.now()+ms;let error;while(Date.now()<end){try{const v=await f();if(v)return v}catch(e){error=e}await sleep(50)}throw error||Error('Timed out')}
let requests=[], seenDriveSchema=false, contentRequests=[];
let metadataStatus, secondaryMetadataStatus, exportStatus, holdMetadata=false, releaseMetadata;
const google=https.createServer({key:fs.readFileSync(root+'/key'),cert:fs.readFileSync(root+'/cert')},async(req,res)=>{
 const u=new URL(req.url,'https://127.0.0.1');requests.push(u.pathname);res.setHeader('Content-Type','application/json');
 if(u.pathname==='/token'){
  let data='';for await(const b of req)data+=b; const fields=new URLSearchParams(data), code=fields.get('code');
  if(fields.get('grant_type')==='refresh_token'){
   assert.equal(fields.get('refresh_token'),'drive-offline-narrow');
   return res.end(JSON.stringify({access_token:'drive-token-canary',expires_in:3600,scope:metadataScope}));
  }
  assert(['test-code','unsolicited','declined','no-offline','grant-wrong-account','grant-right-account','grant-narrow','secondary'].includes(code));
  const grant=code.startsWith('grant-');
  const scope=code==='unsolicited' ? `${metadataScope} ${contentScope}` : grant || code==='no-offline' ? contentScope : metadataScope;
  const subject=['grant-wrong-account','secondary'].includes(code) ? 'drive-token-wrong' : 'drive-token-canary';
  return res.end(JSON.stringify({access_token:subject,expires_in:code==='grant-narrow'?2:3600,scope,
   ...(code!=='no-offline'&&{refresh_token:code==='grant-narrow'?'drive-offline-narrow':'drive-offline'})}));
 }
 if(u.pathname==='/profile'){
  if(req.headers.authorization==='Bearer drive-token-wrong')return res.end(JSON.stringify({sub:'account-2',email:'other@example.test'}));
  assert.equal(req.headers.authorization,'Bearer drive-token-canary');
  return res.end(JSON.stringify({sub:'account-1',email:'owner@example.test'}));
 }
 if(u.pathname==='/drive/files'){
  assert.equal(u.searchParams.get('pageSize'),'10');
  const secondary=req.headers.authorization==='Bearer drive-token-wrong';
  if(!secondary)assert.equal(req.headers.authorization,'Bearer drive-token-canary');
  const status=secondary?secondaryMetadataStatus:metadataStatus;
  if(status){
   res.statusCode=status;
   if(!secondary&&holdMetadata)await new Promise(resolve=>{releaseMetadata=resolve});
   return res.end(JSON.stringify({error:{message:'private-drive-provider-detail'}}));
  }
  return res.end(JSON.stringify({files:[{id:'file-1',name:secondary?'Secondary document':'Fixture document'}]}));
 }
 assert.equal(req.headers.authorization,'Bearer drive-token-canary');
 if(u.pathname==='/drive/files/file-1/export'){
  assert.equal(req.method,'GET');assert.deepEqual([...u.searchParams],[['mimeType','text/plain']]);
  if(exportStatus){res.statusCode=exportStatus;return res.end('{}');}
  contentRequests.push('document');res.setHeader('Content-Type','text/plain');return res.end(documentText);
 }
 const record=/^\/drive\/files\/(file-1|file-2|denied|oversize|shortcut)$/.exec(u.pathname);
 if(record){
  const id=record[1];assert.equal(req.method,'GET');assert.equal(u.searchParams.get('supportsAllDrives'),'true');
  if(u.searchParams.get('alt')==='media'){
   assert.equal(id,'file-2');contentRequests.push('uploaded');res.setHeader('Content-Type','text/plain');return res.end(capturedText);
  }
  assert.equal(u.searchParams.get('fields'),'id,name,mimeType,trashed,size,capabilities(canDownload)');
  return res.end(JSON.stringify({id, name:id==='file-1'?'Fixture document':'Fixture upload',
   mimeType:id==='file-1'?'application/vnd.google-apps.document':id==='shortcut'?'application/vnd.google-apps.shortcut':'text/plain',
   size:id==='oversize'?String(11*1024*1024):'100',trashed:false,capabilities:{canDownload:id!=='denied'}}));
 }
 res.statusCode=404;res.end('{}');
});await new Promise(r=>google.listen(0,'127.0.0.1',r));const origin=`https://127.0.0.1:${google.address().port}`;
const model=http.createServer(async(req,res)=>{let raw='';for await(const b of req)raw+=b;const p=JSON.parse(raw);const last=p.messages.at(-1);let message;
 const spec=p.tools?.find(tool=>tool.function?.name==='integration_read');
 if(spec?.function?.parameters?.properties?.integration?.enum?.includes('google-drive'))seenDriveSchema=true;
 const tool=(id,name,args)=>({role:'assistant',content:null,tool_calls:[{id,type:'function',function:{name,arguments:JSON.stringify(args)}}]});
 const query=p.messages.findLast(item=>item.role==='user')?.content;
 if(query==='Recover the Drive lookup'){
  const names=(p.tools||[]).map(tool=>tool.function.name);
  assert(names.includes('integration_read'));assert(names.includes('search_past_chats'));
  for(const denied of ['gmail_prepare_send','shell','write_file','browser_click','mcp_call'])assert(!names.includes(denied),denied);
  assert(p.messages.some(item=>item.role==='assistant'&&typeof item.content==='string'&&item.content.includes('Fixture document')));
  if(last.role!=='tool')message=tool('recovery-forbidden','integration_read',{integration:'gmail',operation:'search',query:'unrelated'});
  else if(last.tool_call_id==='recovery-forbidden'){
   assert.match(last.content,/This continuation can only read the selected connection|invalid_tool_call/i);
   message=tool('recovery-drive','integration_read',{integration:'google-drive',path:'files?pageSize=10'});
  }else{
   assert(last.content.includes('Fixture document'));
   message={role:'assistant',content:'Read-only recovery verified the fixture document.'};
  }
 }else if(query==='Recover the exact Drive account'){
  const parameters=spec?.function?.parameters;
  assert.deepEqual(parameters?.properties?.integration?.enum,['google-drive']);
  assert.deepEqual(parameters?.properties?.account?.enum,['google-drive']);
  assert(parameters.required.includes('account'));
  if(last.role!=='tool')message=tool('wrong-account','integration_read',{integration:'google-drive',operation:'read_content',id:'file-1',account:'google-drive-'+'c'.repeat(32)});
  else if(last.tool_call_id==='wrong-account'){
   assert.match(last.content,/This continuation can only read the selected connection|invalid_tool_call/i);
   message=tool('right-account','integration_read',{integration:'google-drive',operation:'read_content',id:'file-1',account:'google-drive'});
  }else{
   assert.match(last.content,/signed delivery date is 2026-12-07/);
   message={role:'assistant',content:'Scoped recovery verified the exact account and document.'};
  }
 }else if(last.role==='tool')message={role:'assistant',content:last.content};
 else if(typeof query==='string'&&query.startsWith('Drive fixture arguments '))
  message=tool('drive-fixture-call','integration_read',{integration:'google-drive',...JSON.parse(query.slice('Drive fixture arguments '.length))});
 else if(typeof query==='string'&&query.startsWith('Read exact Drive content ')){
  assert(spec?.function?.parameters?.properties?.operation?.enum?.includes('read_content'));
  message=tool('content-call','integration_read',{integration:'google-drive',operation:'read_content',id:query.split(' ').at(-1)});
 }
 else if(query==='Read Drive account access')message=tool('status-call','integration_read',{integration:'google-drive',operation:'status'});
 else message=tool('drive-call','integration_read',{integration:'google-drive',path:'files?pageSize=10'});
 res.setHeader('Content-Type','application/json');res.end(JSON.stringify({choices:[{message}]}));});await new Promise(r=>model.listen(0,'127.0.0.1',r));
let child,base,passed=false;
async function api(route,body,method,status=200){const response=await fetch(base+route,{method:method||(body?'POST':'GET'),headers:{Authorization:'Bearer '+token,...(body?{'Content-Type':'application/json'}:{})},body:body?JSON.stringify(body):undefined});const value=await response.json();assert.equal(response.status,status,JSON.stringify(value));return value}
try{
 fs.mkdirSync(root+'/workspace');const log=root+'/host.log';const fd=fs.openSync(log,'a');
 child=spawn(app,['serve',root+'/workspace',root+'/state','127.0.0.1:0'],{env:{HOME:root,PATH:'/usr/bin:/bin',KAGEHA_HOME:root+'/home',KAGEHA_CREDENTIAL_KEY_FILE:key,KAGEHA_SERVER_TOKEN:token,KAGEHA_MODEL:'fixture',KAGEHA_PROVIDER_URL:`http://127.0.0.1:${model.address().port}/v1/chat/completions`,CURL_CA_BUNDLE:root+'/cert',KAGEHA_OAUTH_GOOGLE_DRIVE_AUTHORIZE_URL:origin+'/authorize',KAGEHA_OAUTH_GOOGLE_DRIVE_TOKEN_URL:origin+'/token',KAGEHA_OAUTH_GOOGLE_DRIVE_PROFILE_URL:origin+'/profile',KAGEHA_OAUTH_GOOGLE_DRIVE_API_URL:origin+'/drive'},stdio:['ignore',fd,fd]});fs.closeSync(fd);
 base=await until(()=>{if(child.exitCode!==null)throw Error(fs.readFileSync(log,'utf8'));const m=fs.readFileSync(log,'utf8').match(/listening on ([^\s]+)/);return m&&'http://'+m[1]});
 await api('/api/integrations/google-drive/setup',{client_id:'fixture-client',redirect_uri:base+'/api/integrations/google-drive/callback'},'PUT');
 const drive='/api/integrations/google-drive';
 async function consent(code,{content=false,status=200}={}){
  const flow=await api(drive+'/connect',{enable_drive_content:content}), auth=new URL(flow.authorization_url);
  assert.deepEqual(auth.searchParams.get('scope').split(' '),['openid','email',content?contentScope:metadataScope]);
  assert.equal(auth.searchParams.get('include_granted_scopes'),'false');assert.equal(auth.searchParams.get('prompt'),'consent');
  return api(drive+'/callback?'+new URLSearchParams({state:auth.searchParams.get('state'),code}),undefined,undefined,status);
 }
 await consent('test-code');
 const session=await api('/api/sessions',{}),chat=session.session_id;
 async function turn(message='Read the fixture drive'){let done=false;const pending=api('/api/chat/send',{session_id:chat,client_request_id:crypto.randomUUID(),message}).finally(()=>done=true);pending.catch(()=>{});await until(async()=>{if(done)return true;const s=await api('/api/sessions/'+chat);if(s.pending_approval)await api('/api/approvals',{approval_id:s.pending_approval.approval_id,approved:true});return done});await pending;const state=await api('/api/sessions/'+chat);return state.messages.filter(m=>m.role==='assistant').at(-1).text;}
 assert((await turn()).includes('Fixture document'));assert(requests.includes('/drive/files'));assert(seenDriveSchema,'authorized Drive must appear in the model-facing tool schema');
 const recovered=await api('/api/chat/connector-recovery',{session_id:chat,client_request_id:'personal-'+crypto.randomUUID(),message:'Recover the Drive lookup',event_stream:'session',personal_connector_recovery:'google-drive'});
 const completed=await until(async()=>{const log=await api('/api/sessions/'+chat+'/events?turn_id='+recovered.turn_id);
  return log.events.find(event=>event.kind==='done');});
 assert.equal(completed.payload.message,'Read-only recovery verified the fixture document.');
 const readContent=id=>turn('Read exact Drive content '+id);
 async function driveReadCard(args){
  await turn('Drive fixture arguments '+JSON.stringify(args));
  const session=await api('/api/sessions/'+chat);
  const reply=session.messages.findLast(row=>row.role==='assistant');
  const feed=await api('/api/sessions/'+chat+'/events?turn_id='+reply.turn_id);
  const card=feed.events.find(event=>event.tool_card?.name==='integration_read' && event.tool_card?.result_preview)?.tool_card;
  assert.ok(card);
  assert.doesNotMatch(card.result_preview,/private-drive-provider-detail|token-canary/);
  return card;
 }
 function assertRecovery(card,account,operation,state='needs_verification'){
  assert.equal(card.status,'blocked');
  assert.equal(card.connectorOutcome?.connector,'google-drive');
  assert.equal(card.connectorOutcome.account,account);
  assert.equal(card.connectorOutcome.operation,operation);
  assert.equal(card.connectorOutcome.state,state);
  assert.equal(card.connectorOutcome.recovery,'manage_access');
 }
 const withheld=requests.length;
 assert.match(await readContent('file-1'),/content_access_required/);
 assert.equal(requests.length,withheld,'metadata-only grant must stop before calling Drive');
 assert.equal((await api(drive)).content_access,false);
 for(const [code,status] of [['declined',403],['no-offline',403],['grant-wrong-account',409]]){
  await consent(code,{content:true,status});
  const existing=await api(drive);assert.equal(existing.content_access,false);assert.equal(existing.connected,true);
  assert.equal(existing.email,'owner@example.test');
 }
 await consent('unsolicited');assert.equal((await api(drive)).content_access,false);
 assert.match(await readContent('file-1'),/content_access_required/);
 assert.equal(contentRequests.length,0);
 await consent('grant-right-account',{content:true});
 assert.equal((await api(drive)).content_access,true);
 assert.match(await turn('Read Drive account access'),/"content_access":true/);
 const exact=await api('/api/chat/connector-recovery',{session_id:chat,client_request_id:'personal-'+crypto.randomUUID(),message:'Recover the exact Drive account',event_stream:'session',personal_connector_recovery:'google-drive',personal_connector_account:'google-drive'});
 const exactResult=await until(async()=>{const log=await api('/api/sessions/'+chat+'/events?turn_id='+exact.turn_id);
  return log.events.find(event=>event.kind==='done');});
 assert.equal(exactResult.payload.message,'Scoped recovery verified the exact account and document.');
 assert.match(await readContent('file-1'),/signed delivery date is 2026-12-07/);
 assert.match(await readContent('file-2'),/uploaded file: quartz/);
 assert.match(await readContent('denied'),/does not allow this account to download/);
 assert.match(await readContent('oversize'),/exceeds the 10 MiB/);
 assert.match(await readContent('shortcut'),/no supported native text extraction/);
 assert.deepEqual(contentRequests,['document','document','uploaded']);
 const primary='google-drive';
 const metadata={path:'files?pageSize=10',account:primary};
 const content={operation:'read_content',id:'file-1',account:primary};
 metadataStatus=403;
 const forbidden=await driveReadCard(metadata);
 assert.equal(forbidden.status,'failed');assert.equal(forbidden.connectorOutcome,undefined);
 assert.equal((await api(drive)).read_access,undefined);
 metadataStatus=401;
 assertRecovery(await driveReadCard(metadata),primary,'read');
 const beforeStatus=requests.length;
 assert.equal((await api(drive)).read_access.state,'reconnect');
 assert.equal(requests.length,beforeStatus);
 exportStatus=404;
 const missing=await driveReadCard(content);
 assert.equal(missing.status,'failed');assert.equal(missing.connectorOutcome,undefined);
 exportStatus=401;
 assertRecovery(await driveReadCard(content),primary,'read_content');
 exportStatus=undefined;

 const secondary=await api(drive+'/accounts',{});
 await api(drive+'/callback?'+new URLSearchParams({state:new URL(secondary.authorization_url).searchParams.get('state'),code:'secondary'}));
 const mixed=await driveReadCard({path:metadata.path});
 assertRecovery(mixed,primary,'read');
 assert.equal(mixed.connectorOutcome.partial,true);
 assert.equal(JSON.parse(mixed.result_preview).accounts.find(row=>row.id===secondary.account).data.files[0].name,'Secondary document');
 assert.equal((await api(drive+'/accounts/'+secondary.account)).read_access,undefined);
 const primaryAccess=(await api(drive)).read_access;
 secondaryMetadataStatus=401;
 assertRecovery(await driveReadCard({...metadata,account:secondary.account}),secondary.account,'read');
 assert.equal((await api(drive+'/accounts/'+secondary.account)).read_access.state,'reconnect');
 assert.deepEqual((await api(drive)).read_access,primaryAccess);
 secondaryMetadataStatus=undefined;
 const secondaryPath=drive+'/accounts/'+secondary.account;
 await api(secondaryPath,{expected_revision:(await api(secondaryPath)).credential_revision},'DELETE');

 holdMetadata=true;
 const delayed=driveReadCard(metadata);
 try{
  await until(()=>releaseMetadata);
  await consent('grant-right-account',{content:true});
 }finally{
  metadataStatus=undefined;
  holdMetadata=false;
  releaseMetadata?.();
 }
 const oldRejection=await delayed;
 assert.equal(oldRejection.connectorOutcome,undefined);
 assert.equal((await api(drive)).read_access,undefined);
 await consent('test-code');assert.equal((await api(drive)).content_access,false);
 assert.match(await readContent('file-1'),/content_access_required/);
 await consent('grant-narrow',{content:true});
 assert.equal((await api(drive)).content_access,true);
 assert.match(await readContent('file-1'),/content access changed during this read/);
 assert.equal((await api(drive)).content_access,false);
 assert.deepEqual(contentRequests,['document','document','uploaded']);
 await consent('grant-right-account',{content:true});
 assert.equal((await api(drive)).content_access,true);
 await api(drive,{expected_revision:(await api(drive)).credential_revision},'DELETE');const previous=requests.filter(x=>x.includes('/files')).length;
 const after=await turn();assert(!after.includes('Fixture document'));assert.equal(requests.filter(x=>x.includes('/files')).length,previous);
 assert.equal((await api(drive)).content_access,false);
 assertRecovery(await driveReadCard(metadata),primary,'read','disconnected');
 assertRecovery(await driveReadCard(content),primary,'read_content','disconnected');
 for(const read of [metadata,content]){
  const unknown=await driveReadCard({...read,account:secondary.account});
  assert.equal(unknown.status,'failed');assert.equal(unknown.connectorOutcome,undefined);
 }
 passed=true;console.log(JSON.stringify({oauth:true,drive_metadata_read:true,scope_upgrade:true,document_export:true,uploaded_text:true,scope_downgrade:true,revoked_read_blocked:true}));
}finally{if(!passed&&fs.existsSync(root+'/host.log'))console.error(fs.readFileSync(root+'/host.log','utf8').slice(-2000));if(child){child.kill('SIGTERM');await sleep(200);if(child.exitCode===null)child.kill('SIGKILL')}for(const s of [google,model])s.closeAllConnections();await Promise.all([google,model].map(s=>new Promise(r=>s.close(r))));fs.rmSync(root,{recursive:true,force:true});}

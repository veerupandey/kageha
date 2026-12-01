// Native Google adapter and Personal follower with disposable loopback providers.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import https from 'node:https';
import http from 'node:http';
import crypto from 'node:crypto';
import {spawn,execFileSync} from 'node:child_process';
import {journal} from '../../../integrations/personal/assistant.mjs';
import {hostedDesk} from '../../../integrations/personal/hosted.mjs';
import {advance,backend} from '../../../integrations/personal/runtime.mjs';
const app=process.env.KAGEHA_LOOP_BIN;
assert(app,'Set KAGEHA_LOOP_BIN to an absolute path');
const root=fs.mkdtempSync('/tmp/kageha-calendar-e2e-');
const key=root+'/vault.key';fs.writeFileSync(key,crypto.randomBytes(32),{mode:0o600});
execFileSync('/usr/bin/openssl',['req','-x509','-newkey','rsa:2048','-nodes','-keyout',root+'/key','-out',root+'/cert','-subj','/CN=localhost','-addext','subjectAltName=IP:127.0.0.1','-days','1'],{stdio:'ignore'});
const token='calendar-test-server-token-123456789';
const mixedText='Mixed calendar fixture: Check my Google Calendar for Friday and also draft a matcha holiday caption.';
const independentCaption='Independent caption: Ready for the holidays.';
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function until(f,ms=45000){const end=Date.now()+ms;let error;while(Date.now()<end){try{const v=await f();if(v)return v}catch(e){error=e}await sleep(50)}throw error||Error('Timed out')}
let requests=[], primaryCalendarEnabled=false, workCalendarEnabled=true, primaryCalendarAuthorized=true;
let pauseRejectedRead=false, rejectedReadStarted=false, releaseRejectedRead;
let followedCalendar="original", reusePrimaryEmail=false, blockedReadStarted=false, releaseBlockedRead;
const followedUid="calendar-rebind-fixture@example.test";
const followedOrganizer="organizer@example.test";
const originalEvent={
 id:"original-event",iCalUID:followedUid,organizer:{email:followedOrganizer},
 status:"confirmed",summary:"Fixture appointment",sequence:4,
 start:{dateTime:"2030-01-09T16:00:00-08:00",timeZone:"America/Vancouver"},
 updated:"2030-01-08T12:00:00Z",description:"private-calendar-detail",
};
const movedEvent={
 ...originalEvent,id:"relocated-event",sequence:5,
 start:{dateTime:"2030-01-15T17:20:00-08:00",timeZone:"America/Vancouver"},
 updated:"2030-01-08T17:00:00Z",
};
const google=https.createServer({key:fs.readFileSync(root+'/key'),cert:fs.readFileSync(root+'/cert')},async(req,res)=>{
 const u=new URL(req.url,'https://127.0.0.1');requests.push(u.pathname);res.setHeader('Content-Type','application/json');
 if(u.pathname==='/token'){
   let data='';for await(const b of req)data+=b;
   const code=new URLSearchParams(data).get('code');assert(['primary','work'].includes(code));
   return res.end(JSON.stringify({access_token:`${code}-token-canary`,refresh_token:`${code}-refresh-canary`,expires_in:3600,scope:'openid email https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/drive.metadata.readonly'}));
 }
 const auth=req.headers.authorization;
 assert(['Bearer primary-token-canary','Bearer work-token-canary'].includes(auth));
 const identity=auth.startsWith('Bearer work')?'work':'primary';
 if(u.pathname==='/profile')return res.end(JSON.stringify({sub:`account-${identity}`,
   email:reusePrimaryEmail?"primary@example.test":`${identity}@example.test`}));
 if(u.pathname==='/calendar/users/me/calendarList')return res.end(JSON.stringify({items:[{id:'primary',summary:'Work'}]}));
 const eventPath='/calendar/calendars/primary/events';
 if(u.pathname===eventPath && u.searchParams.has('iCalUID')){
   assert.equal(req.method,'GET');
   assert.equal(identity,'primary','A different account tried to read the original tracked event');
   assert.equal(u.searchParams.get('iCalUID'),followedUid);
   assert.equal(u.searchParams.get('showDeleted'),'true');
   assert.deepEqual([...u.searchParams.keys()].sort(),['fields','iCalUID','maxResults','showDeleted']);
   if(followedCalendar==="blocked"){
     blockedReadStarted=true;
     await new Promise(resolve=>{releaseBlockedRead=resolve});
   }
   const items={
     original:[originalEvent],
     absent:[],
     sparse:[{id:originalEvent.id,status:"cancelled"}],
     ambiguous:[originalEvent,movedEvent],
     blocked:[movedEvent],
     moved:[movedEvent],
   }[followedCalendar];
   assert(items,"Unexpected fixture Calendar state");
   return res.end(JSON.stringify({items}));
 }
 if(u.pathname===eventPath+"/"+movedEvent.id){
   assert.equal(req.method,'GET');
   assert.equal(identity,'primary');
   assert.deepEqual([...u.searchParams.keys()],['fields']);
   return res.end(JSON.stringify(followedCalendar==='cancelled'?
     {id:movedEvent.id,status:"cancelled"} : movedEvent));
 }
 if(u.pathname==='/calendar/calendars/primary/events'){
   if(u.searchParams.get('fields')==='kind'){
     assert.equal(req.method,'GET');
     assert.equal(u.searchParams.get('maxResults'),'1');
     assert.equal(u.searchParams.size,2);
     if(identity==='primary'&&!primaryCalendarEnabled){
       res.statusCode=403;
       return res.end(JSON.stringify({error:{details:[{reason:'SERVICE_DISABLED',metadata:{consumer:'provider-private-detail'}}]}}));
     }
     return res.end(JSON.stringify({kind:'calendar#events'}));
   }
   assert.equal(u.searchParams.get('maxResults'),'10');
   if(identity==='primary'&&!primaryCalendarAuthorized){
     if(pauseRejectedRead){
       rejectedReadStarted=true;
       await new Promise(resolve=>{releaseRejectedRead=resolve});
     }
     res.statusCode=401;
     return res.end(JSON.stringify({error:{message:'provider-private-detail'}}));
   }
   if(identity==='primary'?!primaryCalendarEnabled:!workCalendarEnabled){
     res.statusCode=403;
     return res.end(JSON.stringify({error:{details:[{reason:'SERVICE_DISABLED',metadata:{consumer:'provider-private-detail'}}]}}));
   }
   return res.end(JSON.stringify({items:[{id:'event-1',summary:`Fixture meeting ${identity}`}]}));
 }
 if(u.pathname==='/drive/files'){
   if(u.searchParams.get('fields')==='kind'){
     assert.equal(req.method,'GET');
     assert.equal(u.searchParams.get('pageSize'),'1');
     assert.equal(u.searchParams.size,2);
     return res.end(JSON.stringify({kind:'drive#fileList'}));
   }
   const query=u.searchParams.get('q');
   if(query==='all-fail-test'||(identity==='work'&&query==='partial-test')){res.statusCode=503;return res.end('{}');}
   if(u.searchParams.has('pageToken'))assert.equal(u.searchParams.get('pageToken'),`${identity}-page`);
   return res.end(JSON.stringify({files:[{id:'same-file-id',name:`Fixture file ${identity}`}],nextPageToken:`${identity}-page`}));
 }
 res.statusCode=404;res.end('{}');
});await new Promise(r=>google.listen(0,'127.0.0.1',r));const origin=`https://127.0.0.1:${google.address().port}`;
const model=http.createServer(async(req,res)=>{let raw='';for await(const b of req)raw+=b;const p=JSON.parse(raw);const last=p.messages.at(-1);let message;
 const prompt=p.messages.findLast(item=>item.role==='user')?.content;
 const mixed=typeof prompt==='string'&&prompt.includes(mixedText);
 if(last.role==='tool')message={role:'assistant',content:mixed?independentCaption:last.content};
 else {
   let args;
   if(mixed)args={integration:'google-calendar',path:'calendars/primary/events?maxResults=10'};
   else try{args=JSON.parse(prompt)}catch{}
   message=args?
     {role:'assistant',content:null,tool_calls:[{id:'connector-call',type:'function',function:{name:'integration_read',arguments:JSON.stringify(args)}}]}:
     {role:'assistant',content:'{}'};
 }
 res.setHeader('Content-Type','application/json');res.end(JSON.stringify({choices:[{message}]}));});await new Promise(r=>model.listen(0,'127.0.0.1',r));
let child,base,gatewayDb,passed=false;
async function api(route,body,method,expected=200){const response=await fetch(base+route,{method:method||(body?'POST':'GET'),headers:{Authorization:'Bearer '+token,...(body?{'Content-Type':'application/json'}:{})},body:body?JSON.stringify(body):undefined});const value=await response.json();assert.equal(response.status,expected,JSON.stringify(value));return value}
try{
 fs.mkdirSync(root+'/workspace');const log=root+'/host.log';const fd=fs.openSync(log,'a');
 const env={HOME:root,PATH:'/usr/bin:/bin',KAGEHA_HOME:root+'/home',KAGEHA_CREDENTIAL_KEY_FILE:key,KAGEHA_SERVER_TOKEN:token,
   KAGEHA_MODEL:'fixture',KAGEHA_PROVIDER_URL:`http://127.0.0.1:${model.address().port}/v1/chat/completions`,CURL_CA_BUNDLE:root+'/cert'};
 for(const [service,resource] of [['GOOGLE_CALENDAR','calendar'],['GOOGLE_DRIVE','drive'],['GMAIL','gmail']]) {
   for(const [key,value] of Object.entries({AUTHORIZE_URL:'authorize',TOKEN_URL:'token',PROFILE_URL:'profile',API_URL:resource})) {
     env[`KAGEHA_OAUTH_${service}_${key}`]=`${origin}/${value}`;
   }
 }
 child=spawn(app,['serve',root+'/workspace',root+'/state','127.0.0.1:0'],{env,stdio:['ignore',fd,fd]});fs.closeSync(fd);
 base=await until(()=>{if(child.exitCode!==null)throw Error(fs.readFileSync(log,'utf8'));const m=fs.readFileSync(log,'utf8').match(/listening on ([^\s]+)/);return m&&'http://'+m[1]});
 const route=integration=>`/api/integrations/${integration}`;
 const redirect=integration=>`${route(integration)}/callback`;
 await api(route('gmail')+'/setup',{client_id:'fixture-client',redirect_uri:base+redirect('gmail')},'PUT');
 const complete=(flow,code,override)=>{
   const auth=new URL(flow.authorization_url);
   return `${override??new URL(auth.searchParams.get('redirect_uri')).pathname}?${new URLSearchParams({state:auth.searchParams.get('state'),code})}`;
 };
 const session=await api('/api/sessions',{}),chat=session.session_id;
 async function turn(args,checkCard){
   let done=false;
   const pending=api('/api/chat/send',{session_id:chat,client_request_id:crypto.randomUUID(),message:JSON.stringify(args)}).finally(()=>done=true);
   pending.catch(()=>{});
   await until(async()=>{
     if(done)return true;
     const state=await api('/api/sessions/'+chat);
     if(state.pending_approval)await api('/api/approvals',{approval_id:state.pending_approval.approval_id,approved:true});
     return done;
   });
   await pending;
   const state=await api('/api/sessions/'+chat);
   const reply=state.messages.filter(message=>message.role==='assistant').at(-1);
   if(checkCard){
     const feed=await api('/api/sessions/'+chat+'/events?turn_id='+reply.turn_id);
     const card=feed.events.find(event=>event.tool_card?.name==='integration_read'&&event.tool_card?.result_preview)?.tool_card;
     assert(card,'Expected the real native integration result card');
     return checkCard(card,reply.turn_id) ?? reply.text;
   }
   return reply.text;
 }
 const calendarCard=(status,partial=false)=>(card,turnId)=>{
   assert.equal(card.status,status);
   const {connectorOutcome:outcome}=card;
   assert.deepEqual(outcome,{connector:'google-calendar',account:'google-calendar',state:'provider_disabled',operation:'read',turnId,
     message:partial?'Google Calendar API is disabled for one or more requested accounts.':
       'Google Calendar API is disabled for this OAuth project.',...(partial&&{partial:true})});
   assert.doesNotMatch(card.result_preview,/provider-private-detail|token-canary/);
 };
 const calendarRecoveryCard=state=>(card,turnId)=>{
   assert.equal(card.status,'blocked');
   assert.deepEqual(card.connectorOutcome,{
     connector:'google-calendar',account:'google-calendar',state,operation:'read',recovery:'manage_access',turnId,showRecovery:true,
     message:state==='disconnected'?'Connect Google Calendar to finish this read.':'Verify or reconnect Google Calendar to finish this read.',
   });
   assert.doesNotMatch(card.result_preview,/provider-private-detail|token-canary/);
   return card.result_preview;
 };
 for(const [integration,scope,path,label,callback] of [
   ['google-calendar','calendar.readonly','calendars/primary/events?maxResults=10','Fixture meeting','gmail'],
   ['google-drive','drive.metadata.readonly','files','Fixture file','gmail'],
 ]) {
   if(integration==='google-calendar'){
     const disconnected=JSON.parse(await turn({integration,path},calendarRecoveryCard('disconnected')));
     assert.equal(disconnected.status,'disconnected');
   }
   const primary=await api(route(integration)+'/connect',{});
   assert(new URL(primary.authorization_url).searchParams.get('scope').includes(scope));
   await api(complete(primary,'primary'));
   if(integration==='google-calendar'){
     const denied=JSON.parse(await turn({integration,path,account:integration},calendarCard('blocked')));
     assert.equal(denied.status,'provider_disabled');
     assert.equal(denied.items,undefined);
   }
   const second=await api(route(integration)+'/accounts',{});
   assert.match(new URL(second.authorization_url).searchParams.get('prompt'),/select_account/);
   const wrongCallback=callback==='gmail'?integration:'gmail';
   await api(complete(second,'work',redirect(wrongCallback)),undefined,'GET',400);
   await api(complete(second,'work',redirect(callback)));
   const inventory=await api(route(integration));
   assert.equal(inventory.email,'primary@example.test');
   assert.deepEqual(inventory.accounts.map(item=>item.email),['work@example.test']);
   assert(!JSON.stringify(inventory).includes('token-canary'));
   assert.equal(inventory.read_access,undefined);
   const expectedAccess=integration==='google-calendar'?'provider_disabled':'ready';
   const checked=await api(route(integration)+'/check-access',{});
   assert.equal(checked.state,expectedAccess);
   assert.deepEqual(Object.keys(checked).sort(),['checkedAt','state']);
   const workAccess=await api(route(integration)+'/accounts/'+second.account+'/check-access',{});
   assert.equal(workAccess.state,'ready');
   const afterCheck=requests.length;
   const readAccess=await api(route(integration));
   assert.deepEqual(readAccess.read_access,checked);
   assert.deepEqual(readAccess.accounts[0].read_access,workAccess);
   assert.equal(requests.length,afterCheck,'A status read must not call the provider.');
   if(integration==='google-calendar'){
     const partial=JSON.parse(await turn({integration,path},calendarCard('done',true)));
     assert.equal(partial.status,'partial');
     assert.equal(partial.accounts.find(row=>row.id===integration).error_code,'provider_disabled');
     assert.match(JSON.stringify(partial.accounts.find(row=>row.id===second.account).data),/Fixture meeting work/);
     workCalendarEnabled=false;
     const blocked=JSON.parse(await turn({integration,path},calendarCard('blocked')));
     assert.equal(blocked.status,'error');
     assert(blocked.accounts.every(row=>row.error_code==='provider_disabled'&&row.data==null));
     workCalendarEnabled=true;
     primaryCalendarEnabled=true;
     assert.equal((await api(route(integration)+'/check-access',{})).state,'ready');
     primaryCalendarAuthorized=false;
     const expired=JSON.parse(await turn({integration,path},(card,turnId)=>{
       assert.equal(card.status,'done');
       assert.deepEqual(card.connectorOutcome,{
         connector:'google-calendar',state:'needs_verification',operation:'read',aggregate:true,partial:true,turnId,
         message:'One or more Google Calendar accounts need verification to finish this read.',
       });
       assert.doesNotMatch(card.result_preview,/provider-private-detail|token-canary/);
       return card.result_preview;
     }));
     assert.equal(expired.status,'partial');
     assert.equal(expired.accounts.find(row=>row.id===integration).error_code,'needs_verification');
     assert.match(JSON.stringify(expired.accounts.find(row=>row.id===second.account).data),/Fixture meeting work/);
     const exactExpired=JSON.parse(await turn({integration,path,account:integration},calendarRecoveryCard('needs_verification')));
     assert.equal(exactExpired.status,'needs_verification');
     const beforeStatus=requests.length;
     const readiness=await api(route(integration));
     assert.equal(readiness.read_access.state,'reconnect');
     assert.equal(readiness.accounts[0].read_access.state,'ready');
     assert.equal(requests.length,beforeStatus,'Status should reuse the rejected read without another provider call.');

     pauseRejectedRead=true;
     const delayed=turn({integration,path});
     try{
       await until(()=>rejectedReadStarted);
       await api(complete(await api(route(integration)+'/connect',{}),'primary'));
     }finally{
       pauseRejectedRead=false;
       primaryCalendarAuthorized=true;
       releaseRejectedRead?.();
     }
     const afterReplacement=JSON.parse(await delayed);
     assert.equal(afterReplacement.status,'partial');
     assert.equal(afterReplacement.connector_outcome,undefined);
     assert.equal((await api(route(integration))).read_access,undefined);
     assert.equal((await api(route(integration)+'/check-access',{})).state,'ready');
   }
   const status=await turn({integration,operation:'status'});
   assert.match(status,/primary@example.test/);assert.match(status,/work@example.test/);
   assert.equal(JSON.parse(status).accounts.find(row=>row.id===integration).read_access.state,'ready');
   const all = JSON.parse(await turn({integration,path}));
   assert.equal(all.status,'ok');
   const primaryResult=all.accounts.find(row=>row.id===integration);
   const workResult=all.accounts.find(row=>row.id===second.account);
   assert.equal(primaryResult.email,'primary@example.test');
   assert.equal(workResult.email,'work@example.test');
   assert.match(JSON.stringify(primaryResult.data),new RegExp(`${label} primary`));
   assert.match(JSON.stringify(workResult.data),new RegExp(`${label} work`));
   const scoped=await turn({integration,path,account:second.account});
   assert.match(scoped,new RegExp(`${label} work`));
   assert.doesNotMatch(scoped,new RegExp(`${label} primary`));
   if(integration==='google-drive'){
     const partial=JSON.parse(await turn({integration,path:'files?q=partial-test'}));
     assert.equal(partial.status,'partial');
     assert.equal(partial.accounts.find(row=>row.id===integration).status,'ok');
     assert.match(partial.accounts.find(row=>row.id===second.account).error,/HTTP 503/);
     const failed=JSON.parse(await turn({integration,path:'files?q=all-fail-test'}));
     assert.equal(failed.status,'error');
     assert(failed.accounts.every(row=>row.status==='error' && !row.data));
     assert.match(await turn({integration,path:`files?pageToken=${workResult.data.nextPageToken}`,account:workResult.id}),/Fixture file work/);
   }
   await api(`${route(integration)}/accounts/${second.account}`,undefined,'DELETE');
   assert.deepEqual((await api(route(integration))).accounts,[]);
   const previous=requests.length;
   assert(!(await turn({integration,path,account:second.account})).includes(`${label} work`));
   assert.equal(requests.length,previous);
   assert.match(await turn({integration,path}),new RegExp(`${label} primary`));
 }
 await api(route('google-drive')+'/setup',{client_id:'fixture-client',redirect_uri:base+redirect('google-drive')},'PUT');
 const directDrive=await api(route('google-drive')+'/accounts',{});
 assert.equal(new URL(directDrive.authorization_url).searchParams.get('redirect_uri'),base+redirect('google-drive'));
 await api(complete(directDrive,'work'));
 assert.match(await turn({integration:'google-drive',path:'files',account:directDrive.account}),/Fixture file work/);

 const calendar=route('google-calendar');
 const followed=(body,expected=200)=>api(calendar+'/followed-event',body,'POST',expected);
 const reconnect=async code=>api(complete(await api(calendar+'/connect',{}),code));
 async function pinnedCalendarRead(authorization){
   const account='google-calendar';
   const scoped={session_id:chat,client_request_id:'personal-'+crypto.randomBytes(16).toString('hex'),
     message:JSON.stringify({integration:account,account,path:'calendars/primary/events?maxResults=10'}),
     event_stream:'session',personal_connector_recovery:account,personal_connector_account:account,
     personal_connector_authorization_id:authorization};
   const {turn_id}=await api('/api/chat/connector-recovery',scoped);
   assert(turn_id,'The native Calendar recovery must be admitted');
   const feed=await until(async()=>{
     const page=await api('/api/sessions/'+chat+'/events?turn_id='+turn_id+'&include_live=decisions');
     const pending=page.live?.pending_approval;
     if(pending)await api('/api/approvals',{approval_id:pending.approval_id,approved:true});
     return page.events.some(event=>event.kind==='done')&&page;
   });
   const card=feed.events.find(event=>event.tool_card?.name==='integration_read'&&event.tool_card.result_preview)?.tool_card;
   assert(card,'Expected a scoped native Calendar tool result');
   return card;
 }
 const identity={uid:followedUid,organizer:followedOrganizer};
 const seeded=await followed(identity);
 assert.equal(seeded.status,'matched');
 assert.equal(seeded.binding.id,originalEvent.id);
 assert.equal(seeded.reboundFromAuthorizationId,undefined);
 const prior={...identity,binding:seeded.binding};

 const nativeGatewayApi=backend(base,token);
 const owner="+16045550100";
 const gatewayConfig={ownerPhone:owner,timezone:"America/Vancouver",
   hosted:{instance:"http://127.0.0.1:1",origin:"https://desk.example.test",token:"calendar-fixture-only".repeat(3)}};
 const openGateway=()=>{
   gatewayDb?.close();
   gatewayDb=journal(path.join(root,"gateway.sqlite"));
   return hostedDesk(gatewayDb,gatewayConfig,nativeGatewayApi);
 };
 const oldStart=Date.parse(originalEvent.start.dateTime), movedStart=Date.parse(movedEvent.start.dateTime);
 const ics=Buffer.from(["BEGIN:VCALENDAR","VERSION:2.0","METHOD:REQUEST","BEGIN:VEVENT",
   "UID:"+followedUid,"ORGANIZER:mailto:"+followedOrganizer,"SUMMARY:"+originalEvent.summary,
   "SEQUENCE:"+originalEvent.sequence,"DTSTART:"+new Date(oldStart).toISOString().replace(/[-:]|\.000/g,""),
   "END:VEVENT","END:VCALENDAR",""].join("\r\n"));
 let gateway=openGateway();
 primaryCalendarEnabled=false;
 const mixedReadsBefore=requests.filter(route=>route==='/calendar/calendars/primary/events').length;
 await gateway.inbox({id:'mixed-fixture-calendar',sender:owner,text:mixedText,files:[]});
 const mixedTask=await until(async()=>{
   const task=gatewayDb.prepare('SELECT * FROM tasks WHERE text=?').get(mixedText);
   assert(task,'Mixed request must enter the phone gateway');
   if(['unverified','success','failed'].includes(task.state))return task;
   if(task.session){
     const state=await api('/api/sessions/'+task.session);
     if(state.pending_approval)await api('/api/approvals',{approval_id:state.pending_approval.approval_id,approved:true});
   }
   await advance(gatewayDb,task,nativeGatewayApi,null,gatewayConfig);
   return false;
 });
 assert.equal(requests.filter(route=>route==='/calendar/calendars/primary/events').length,mixedReadsBefore+1);
 assert.equal(mixedTask.state,'unverified');
 const mixedReply=gatewayDb.prepare('SELECT text FROM outbox WHERE id=?').get('result:'+mixedTask.id)?.text;
 assert(mixedReply?.includes(independentCaption));
 assert.match(mixedReply,/Google Calendar read access is unavailable because its Google Cloud API is disabled/);
 assert.doesNotMatch(mixedReply,/recovery=|provider-private-detail|token-canary/);
 const mixedWaits=gatewayDb.prepare(`SELECT connector,provider_disabled,calendar_outage,requested,retry,continuation,retired,oauth_state
   FROM personal_connection_waits WHERE task=?`).all(mixedTask.id);
 assert.deepEqual(mixedWaits.map(wait=>({...wait})),[{
   connector:'google-calendar',provider_disabled:1,calendar_outage:1,requested:0,retry:0,continuation:null,retired:0,oauth_state:null,
 }]);
 primaryCalendarEnabled=true;
 const nativeReadsBefore=requests.length;
 const pinnedSuccess=await pinnedCalendarRead(seeded.binding.authorizationId);
 assert.equal(pinnedSuccess.status,'done');
 assert.equal(pinnedSuccess.cached,undefined);
 assert.match(pinnedSuccess.result_preview,/Fixture meeting primary/);
 assert.deepEqual(requests.slice(nativeReadsBefore),['/calendar/calendars/primary/events']);

 assert.equal((await api(route('gmail'))).connected,false);
 await gateway.inbox({id:"forwarded-fixture-calendar",sender:owner,text:"Remind me at the start",
   files:[{name:"fixture.ics",mime:"text/calendar",data:ics.toString("base64")}]});
 const tracked=gatewayDb.prepare("SELECT id FROM followed_events WHERE uid=? AND organizer=?").get(followedUid,followedOrganizer);
 assert(tracked,"The forwarded fixture invitation did not create a followed event");
 const gatewayBinding=()=>JSON.parse(gatewayDb.prepare("SELECT record FROM event_calendar_bindings WHERE event=?")
   .get(tracked.id).record).binding;
 const reminderRows=()=>gatewayDb.prepare("SELECT id,state,receipt FROM outbox WHERE id GLOB ? ORDER BY rowid")
   .all("event:"+tracked.id+":due:*");
 await gateway.pollEvents(oldStart-60_000);
 assert.deepEqual(gatewayBinding(),seeded.binding);
 assert.deepEqual(reminderRows(),[]);

 await api(calendar,undefined,'DELETE');
 await reconnect('primary');
 const beforeStaleGrant=requests.length;
 const staleGrant=await pinnedCalendarRead(seeded.binding.authorizationId);
 assert.equal(staleGrant.status,'blocked');
 assert.equal(staleGrant.connectorOutcome.authorization_changed,true);
 assert.equal(staleGrant.connectorOutcome.account,'google-calendar');
 assert.doesNotMatch(staleGrant.result_preview,/Fixture meeting|token-canary/);
 assert.equal(requests.length,beforeStaleGrant,'A replaced Calendar grant must not reach the provider');

 for(const [scenario,expected] of [['absent','absent'],['ambiguous','ambiguous'],['sparse','ambiguous']]){
   followedCalendar=scenario;
   assert.deepEqual(await followed(prior),{status:expected});
 }
 const beforeForged=requests.length;
 await followed({...prior,binding:{...seeded.binding,id:'unproven-event'}},409);
 await followed({...prior,uid:'other-invitation@example.test'},409);
 await followed({...prior,organizer:'different-organizer@example.test'},409);
 assert.equal(requests.length,beforeForged);

 followedCalendar='blocked';
 const activeRebind=followed(prior,403);
 activeRebind.catch(()=>{});
 await until(()=>blockedReadStarted,10000);
 await api(calendar,undefined,'DELETE');
 releaseBlockedRead();
 await activeRebind;
 await reconnect('primary');

 followedCalendar='moved';
 const rebound=await followed(prior);
 assert.equal(rebound.status,'matched');
 assert.equal(rebound.binding.id,movedEvent.id);
 assert.notEqual(rebound.binding.authorizationId,seeded.binding.authorizationId);
 assert.equal(rebound.reboundFromAuthorizationId,seeded.binding.authorizationId);
 assert.equal(rebound.event.uid,followedUid);
 assert.equal(rebound.event.organizer,followedOrganizer);
 assert.equal(rebound.event.sequence,movedEvent.sequence);
 assert.equal(rebound.event.start,movedEvent.start.dateTime);
 assert.doesNotMatch(JSON.stringify(rebound),/private-calendar-detail|account-primary|token-canary/);

 await gateway.pollEvents(oldStart);
 assert.deepEqual(gatewayBinding(),rebound.binding);
 assert.deepEqual(reminderRows(),[],"The obsolete start must not release an alert");
 assert.equal(gatewayDb.prepare("SELECT due FROM event_alerts WHERE event=?").get(tracked.id).due,movedStart);
 await gateway.pollEvents(movedStart);
 const reminderId="event:"+tracked.id+":due:"+movedStart;
 gateway=openGateway();
 assert.deepEqual(gateway.allowDelivery(reminderId),{allowed:false},"Reopened gateway must verify the new binding before offering the alert");
 await gateway.pollEvents(movedStart);
 const reminder=gateway.outbox().messages.find(row=>row.id===reminderId);
 assert.match(reminder?.text,/Fixture appointment starts now/);
 assert.deepEqual(gateway.allowDelivery(reminderId),{allowed:true});
 const receipt="simulated-rebound-calendar-receipt";
 gateway.messageReceipt({id:reminderId,receipt,state:"sent"});
 gateway.messageReceipt({receipt,state:"delivered"});
 await gateway.pollEvents(movedStart+60_000);
 assert.deepEqual(reminderRows().map(row=>({...row})),[{id:reminderId,state:"delivered",receipt}]);

 followedCalendar='cancelled';
 const boundCancellation=await followed({...identity,binding:rebound.binding});
 assert.equal(boundCancellation.event.cancelled,true);
 assert.equal(boundCancellation.reboundFromAuthorizationId,undefined);

 await api(calendar,undefined,'DELETE');
 reusePrimaryEmail=true;
 await reconnect('work');
 assert.equal((await api(calendar)).email,'primary@example.test');
 const beforeOtherSubject=requests.length;
 await followed(prior,409);
 await followed({...identity,binding:rebound.binding},409);
 assert.equal(requests.length,beforeOtherSubject);

 passed=true;console.log(JSON.stringify({oauth:true,account_discovery:true,calendar_and_drive_reads:true,
   verified_read_access:true,provider_disabled_distinguished:true,ordinary_calendar_read_reports_typed_denial:true,
   mixed_phone_request_preserves_independent_work:true,revoked_read_blocked:true,pinned_calendar_recovery:true,
   exact_calendar_rebind:true,unproven_or_different_subject_denied:true,
   ambiguous_and_sparse_initial_rebind_held:true,in_flight_rebind_revocation_blocked:true,
   gateway_rebound_forwarded_invitation:true,simulated_reminders_at_old_start:0,simulated_reminders_at_new_start:1}));
}finally{releaseBlockedRead?.();gatewayDb?.close();if(!passed&&fs.existsSync(root+'/host.log'))console.error(fs.readFileSync(root+'/host.log','utf8').slice(-2000));if(child){child.kill('SIGTERM');await sleep(200);if(child.exitCode===null)child.kill('SIGKILL')}for(const s of [google,model])s.closeAllConnections();await Promise.all([google,model].map(s=>new Promise(r=>s.close(r))));fs.rmSync(root,{recursive:true,force:true});}

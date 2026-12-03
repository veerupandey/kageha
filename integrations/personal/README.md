# Kageha Personal

A private, single-owner assistant running as a separate Kageha instance. Texts, calls, the paired Mac and the local CLI share a durable task queue. Each new request starts an ordinary Rust chat turn, with its own browser session and a Linux machine available in the Computer panel. Kageha handles tools, permissions, memory and lessons in the personal instance. The companion records incoming messages, delivery receipts, deadlines and routing in SQLite.

For assistants running on the same Mac, the [local iMessage API](IMESSAGE_API.md) exposes a paired inbox, media downloads and native attachment replies over loopback HTTP.

See the [Personal architecture](../../docs/PERSONAL_AGENT_ARCHITECTURE.md) for how channels, private instances, and delivery fit together.

## Use your instance

Open [Kageha Personal](http://127.0.0.1:8889). For the initial login, copy the private token with `pbcopy < ~/.kageha-personal/web.token`. Select a chat and open **Computer** to view its Linux desktop or **Browser** for its browser. The host must be awake and Docker must be running to use the Linux machine.

From the repository root:

```sh
node integrations/personal/personal.mjs ask "Find three repair shops open tomorrow"
node integrations/personal/personal.mjs status
node integrations/personal/personal.mjs ask "Only after four #1"
node integrations/personal/personal.mjs messages
```

WhatsApp, SMS, and iMessage handle greetings and quick answers in one message. For longer requests, a short progress update can tell you what Kageha is doing. Ask “Any updates?” for the latest status, or answer a single pending question directly. Casual replies can include an emoji. The linked-device adapter sends typing indicators while preparing a reply and clears them when its text queue drains. When a request takes longer than two seconds, Kageha sends a short acknowledgement. Regular WhatsApp follow-ups stay in the same chat. Send `/new` to start fresh or `status` for a progress update. Send `status #1`, `cancel #1`, or a follow-up mentioning that number. Use `send result via WhatsApp #1` to change that task’s destination after pairing WhatsApp. Independent requests can run while another task waits for a result or a decision. The CLI supports `KAGEHA_PERSONAL_CONFIG` for another profile.

For phone replies, Personal renders supported Mermaid diagrams into PNG attachments, including flowcharts and sequence diagrams. The accompanying text stays readable in Messages. Asking for Mermaid source preserves the code. Rendering runs locally and uses system fonts (install DejaVu Sans on minimal Linux hosts).

Install FFmpeg on the gateway service’s PATH to deliver verified videos. Personal decodes requested video files before delivery and checks for frame changes and duration when the request specifies them.

The delivery journal records phone task receipt, worker start and completion in `phone_turn_times`. Match the task to its `task-ack:<id>` and `result:<id>` outbox entries and look up their provider acceptance and observed delivery times in `phone_delivery_times`. A missing delivery time means the gateway has yet to observe a handset receipt.

## Build a Linux pilot archive

Run `./scripts/package_personal_linux.sh dist` from the checkout. On a Mac, Docker builds for its Linux architecture in a temporary volume. On Linux, the script uses the host's Rust and Node.js 24 toolchains. The archive includes the four release executables, both web interfaces, bundled skills and the installed messaging dependencies. Its companion SHA-256 file verifies the download.

On the destination, verify the checksum and extract the archive. Run the existing profile setup and service installer from the extracted directory. Use a separate writable directory for the owner's profile. The destination supplies Node.js 24, Chromium and a Docker engine for workstations. Hosted mode also uses PostgreSQL. Video analysis uses FFmpeg, a local Whisper executable and speech weights. Configure the vision capability on the selected model connection.

## Install on another host

Clone the public Kageha repository and run the setup commands from its root. Setup creates a new private directory with fresh credentials for your instance.

```sh
git clone https://github.com/veerupandey/kageha.git
cd kageha
```

Use Node.js 24, a current Kageha checkout, Docker with an accessible engine, and Chrome or Chromium. On Linux the installer uses a systemd user manager. Enable lingering for the service account if it needs to run across logouts. On macOS services run in the logged-in user's launchd domain.

```sh
cargo build --locked --release -p kageha-loop -p kageha-browser -p kageha-workspace \
  --bin kageha-loop --bin kageha-browser --bin kageha-shell-service
npm --prefix frontend ci
npm --prefix frontend run build
npm --prefix integrations/personal ci
docker build -f docker/desktop/Dockerfile -t kageha-desktop:machine-v3 .
node integrations/personal/setup.mjs "$HOME/.kageha-personal" --local
```

Set `chromium` to the installed browser executable if it differs from the system default. In the private `personal.json`, set `model` and `modelUrl` for an existing local model, or configure the personal instance’s provider in Kageha settings. For LM Studio you can also supply `localModel` with the absolute `cli` path, model `key`, and `contextLength` so the backend can load a dedicated alias when it starts. The single-owner pilot uses a 65,536-token context for browser and Docker tool turns. A 32,768-token context exhausted the local model’s budget during the browser follow-up.

```sh
KAGEHA_RELEASE_DIR="$PWD/target/release" node integrations/personal/service.mjs install "$HOME/.kageha-personal"
```

Keep the checkout, frontend build and Node dependencies available at their installed paths. The browser, Rust backend and messaging gateway each have their own supervisor. State, credentials and workspace are in the private instance directory. Point `KAGEHA_RELEASE_DIR` at your actual build output when using a custom Cargo target. Re-running the installer stages the binaries. Once the personal instance is idle, restart the three `org.kageha.personal.{browser,backend,gateway}` services with launchctl or systemctl to activate changes.

## Pair messaging and voice

Set `"channelModels": ["gpt-6.1-terra", "cf-deepseek-v4.1-flash", "cmd-deepseek-v4-flash"]` in the private `personal.json` to set the primary model and ordered fallbacks for messages. Configure and test the providers in the Personal backend’s model settings, then restart the gateway when idle. Omitting the list inherits the backend model. The web UI and agents routed to a shared backend use their own model settings. Set `"allowLocalCodex": false` and restart the Personal backend to disable its local Codex adapter. With a hosted model, channel conversation context and file content used by the model are processed by its provider.

The local installation can run before pairing any external accounts. To connect a carrier, configure a dedicated Twilio number and a public HTTPS reverse proxy. Forward only `/carrier/*` and, if using a remote Mac, `/bridge/*` to the loopback gateway at port 8891. Keep the Rust backend, `/owner/*` and `/internal/*` private. Signatures use the public origin, path and query exactly as received.

- Set `publicUrl` (HTTPS origin), `sid`, `auth`, `ownerPhone`, `number`, and `voicePin` (6–12 digits) in the owner-only configuration. Use international phone numbers starting with `+`. Restart the personal gateway after configuration.
- Point the incoming SMS and WhatsApp message webhook to `POST /carrier/message`. Set `wa` to the registered WhatsApp sender, including its `whatsapp:` prefix. To deliver outside an open WhatsApp conversation, configure `template` with an approved content SID that accepts the message in variable 1. Otherwise pending messages wait for the next inbound WhatsApp message.
- Point the incoming phone call webhook to `POST /carrier/voice`. Calls from the paired owner number require the PIN. Speak a request or ask for status. The call can end while the task continues and the assistant delivers the result by SMS. Audio notes need an STT provider configured in the personal instance.
- To pair iMessage, run the bridge on a signed-in Mac with Messages and the `imsg` command installed. Give that process the macOS permissions required by Messages. In the private `bridge.json`, use the HTTPS origin for a remote server or `http://127.0.0.1:8891` on the same Mac. Set the direct `chatId`, exact sender `owner`, bridge token and an absolute local database path. Set the matching `macOwner` in `personal.json`. Run `node integrations/personal/mac-bridge.mjs /path/to/bridge.json` in that login session. The bridge receives new owner messages after pairing. It can reveal an explicitly approved absolute file path in Finder.
- On a new installation, omit `--local` from setup to collect the origin and paired addresses interactively. Store tokens and the voice PIN in the private profile.

## Approvals and follow-ups

In linked WhatsApp, answer the latest browser or file approval with `yes` or `no`. You can also swipe-reply to a specific approval. If the conversation has moved on, Kageha repeats the action before accepting a new answer.

For a vendor call, the assistant records the exact phone number and script. Reply to the proposed action with `approve #1 P-…` or `deny #1 P-…`, using the exact IDs received. A completed call includes the carrier status and any spoken answer. Reusable call rules in private configuration match both the full number and the full script. For eligible native Kageha approvals, `always approve #1 APPROVAL_ID` saves the exact action fingerprint, `list permissions` displays it and `revoke FINGERPRINT` removes it.

One-time reminders and supported monitors survive a gateway restart. Text “please cancel monitoring” to stop recurring checks and restaurant reply polling in your private Personal profile. One-time reminders and reservations remain active. Restaurant reply monitoring ends at the booked time or an earlier cutoff you provide. Inbox and calendar monitoring uses read-only connectors, lists connection issues in the desk, and adds source-backed changes to the daily digest at `digestHour` in the configured `timezone`. Turn it on in the desk, or configure `monitorInboxAndCalendar` and `defaultChannel`. Operator-defined recurring `watches` use `monitor: "inbox_calendar"` and a timezone-qualified `stop_at` in addition to `id`, `instruction`, `minutes`, and `channel`.

## Scheduled jobs

Ask in regular Kageha chat or in paired iMessage. For example, “Every weekday at 8 AM, send me a short briefing on the latest technology news over iMessage.” Say “Remember America/Vancouver as my scheduling time zone” to set the workspace default. An explicit time zone in a job request takes precedence. Without a saved preference, Kageha can use a consistent time zone from previous owner email schedules or the device’s named time zone.

Text “List scheduled jobs,” “Reschedule scheduled job Tech briefing to 09:30,” or “Cancel scheduled job Tech briefing.” If several jobs have the same name, use the ID from the list. The linked WebUI and iMessage manage the same schedules. Standalone Kageha can keep scheduled results in chat.

The backend runs the job with the chat closed. It retries an unavailable start for up to 30 minutes and reports a missed run if that window expires. Each run uses the saved instruction and selected knowledge bases. iMessage delivery requires an existing paired Personal account. Check a scheduled job's status for the run result and a separate delivery receipt.

### Schedule an app screenshot

Enroll each Mac with the apps it may capture. Run the capture worker in the signed-in Mac session with the current Kageha Computer helper installed and Screen Recording granted. The backend can run on that Mac or on a separate server.

```sh
kageha-loop capture-device enroll https://your-kageha.example /path/to/web.token /path/to/capture-device.json "Office Mac" com.example.App="App Name"
kageha-loop capture-device run /path/to/capture-device.json
```

Use the actual macOS bundle identifier. For example, run `mdls -raw -name kMDItemCFBundleIdentifier /Applications/YourApp.app`. Pass another `BUNDLE_ID=APP_NAME` argument for each app you approve. Enrollment stores a device credential in the private device file. A remote Mac uses the Kageha HTTPS origin. If the backend is behind a proxy, forward the two worker routes `/api/capture-device/claim` and `/api/capture-device/complete` as well as the authenticated enrollment route. To revoke a device immediately, post `{"op":"revoke","id":"DEVICE_ID"}` to the authenticated `/api/capture-devices` route.

Ask “Every weekday at 8 AM America/Vancouver, capture the Codex window on either approved Mac and send it to me on iMessage.” Kageha chooses from the approved devices for that job. Give an exact window title when more than one window may match. The app window must be open and visible. If a Mac is locked, offline, or missing permission, Kageha can try another approved device during the 30-minute retry window. The result includes the device name and capture time.

Paired iMessage and linked WhatsApp can receive an image attachment. SMS and carrier WhatsApp receive a link that requires Kageha sign-in. For a local Personal gateway, set `scheduledFilesOrigin` to the HTTPS origin of the authenticated Kageha WebUI reachable from your phone. Hosted Personal uses its existing private file origin. Carrier WhatsApp uses an approved template outside its conversation window.

### Email a report or a screenshot

In Kageha, open **Settings → Integrations → Gmail**, connect the mailbox with sending enabled, and give Kageha send access. For “email me,” the backend sends to the verified address of the Gmail connection. You can ask in Kageha chat or paired iMessage. App screenshots arrive as JPEG attachments. Report files saved as deliverables are attached, up to eight files totaling 8 MiB.

Each completed run addressed to someone else creates its own message under **Review queued email** in Gmail settings. Open the queued message to see the recipient, body, and attachments, then choose **Send this email** to approve it. Check the job status to see the run and its delivery state.

To have agents work together, create a team in Kageha and name it in the request. For example, “Have the Research team summarize today's news and email me one brief” runs once. Add “every weekday at 8 AM America/Vancouver” to make it recurring. The first team member coordinates the run using its saved instructions, model preferences and tool permissions. Name the workspace knowledge bases you want the job to use. A coordinator can read accounts assigned to it through the configured integrations. Kageha delivers the coordinator's brief once per run.

For parallel or sequential teams, choose a first member whose tool policy allows automatic delegation. Kageha checks that permission when saving and before each run. If access changes, the job status explains the blocker and the scheduler retries during its 30-minute window.

## Email commands

Choose one home workspace for the mailbox. In that workspace’s **Settings → Integrations → Gmail**, connect your own Gmail and add the separate Gmail you want Kageha to use. Enable sending on the dedicated mailbox and assign send preparation to the agents that need it. Use **Email commands** to save the pairing and enable the inbox. The same controls appear in Personal when it is linked to that workspace.

If your Personal desk uses a different backend for phone chats, set `emailCommandWorkspace` in its private `personal.json` with the email home backend `origin` and the absolute path to its private `tokenFile`. Restart the Personal gateway to load the setting.

Send a new email directly from your Gmail to Kageha’s dedicated address. Kageha checks the matching message in your Sent folder and runs it under the home workspace’s existing permissions. Follow-ups and results use the original Gmail thread by default. For example, ask “Have the Research team send me a short brief” or “Capture Codex on my approved Mac and email me the screenshot.” Kageha handles routine choices while you are away and includes essential questions in its email reply. Separate workspace approvals remain available in the corresponding Kageha chat.

To get a one-off result on your phone, add “Send me the result on iMessage” or “Send me the result on WhatsApp” to your email. The Gmail home backend needs access to the paired Personal gateway. WhatsApp uses your linked account’s **Message yourself** chat. Personal sends the answer and supported files from the original Kageha task, where you can also see delivery status. If the send fails or Personal cannot confirm it, Kageha sends one short notice in the original Gmail thread and keeps the result on the task.

Plain-text and rich-text replies use the same Sent verification. Kageha can recall the exact sent reply and its HTML report, other replies in the same conversation, and related conversations from its paired Gmail history. When you ask it to remember a preference, it can save it in the mailbox’s private notes for future conversations. These notes use their own local memory store.

For semantic recall, build the backend with the `zvec` feature and bundle the platform’s native Zvec library in `lib/` alongside the backend binary. Set `KAGEHA_EMAIL_SEMANTIC_MEMORY=1`, `KAGEHA_EMAIL_EMBEDDING_MODEL`, and `KAGEHA_EMAIL_EMBEDDING_BASE_URL` to an OpenAI-compatible embeddings service on a loopback address. The mailbox index is stored with the backend’s private state. Thread, subject, and keyword recall are available when the embeddings service is unavailable.

Replies and scheduled reports to the owner include a formatted email body. Reports use a standalone HTML attachment by default. Ask for PDF or for both HTML and PDF attachments. PDF rendering uses Chromium on the home backend. On a server with a custom Chromium install location, set `KAGEHA_REPORT_CHROMIUM` to the absolute path to its executable. If Chromium is unavailable, Kageha can send HTML for an ordinary report. For a scheduled report with explicitly required PDFs, an incomplete run sends a status email identifying missing files and keeps the available work in the workspace.

When a draft is addressed to someone else, Kageha sends you the exact message to review. Reply directly to that notice with only the `APPROVE` line and the code shown. Each code expires and approves one exact send. Kageha reports the outcome in Gmail.

Run one receiving backend for the dedicated mailbox. Pause email commands before changing the Gmail pairing or moving the home workspace to another host. Keep the backend’s data and credential configuration together when moving it. The Gmail settings show when the receiver last checked the mailbox.

## Test conversation continuity in a private pilot

Set `"personalTopicRouting": "imessage"` to enable topic routing on the pilot. Set it to `true` to include WhatsApp in the same owner journal when `personalContinuity` is also `true`. Configure a ready fast model for the Personal backend’s `route` role. Use `/new` to start a separate topic and use its name to return to it. Disable the flag to roll back routing while retaining topic and delivery history.

In a disposable profile set `"personalContinuity": "imessage"`. Use `true` to include paired WhatsApp after iMessage acceptance. Set it to `false` or omit it to return to the previous routing. The gateway adds task and preference tables without rewriting chats or delivery rows. Run the candidate gateway, Personal desk build, and Rust backend together.

Try a five-slide task, ask “Give me in chat,” then ask “Any news?” while another request is running. Kageha should reuse the final files and caption, show confirmed delivery from the journal, and answer status without a model call. Set a communication preference by texting “From now on, use bullet points.” Edit or remove it in the Personal desk.

The continuity fixtures use a disposable journal and simulated providers. They check file order and hashes, restart replay, revised appointment constraints, concurrent turns, publication verification, model fallback, and exact approval before reservation contact. For pilot acceptance, use an enrolled test handset and a controlled vendor fixture. Use the same acceptance cases when comparing the installed Kageha release with a candidate.

For the Linq iMessage pilot, set `"imessageTapbacks": true` and run the updated Personal hub and gateway. A slow task can react to the owner's original bubble after about two seconds. Quick results and approval prompts use ordinary replies. Set the flag to `false` to restore text acknowledgments. Reactions whose provider response was lost remain in the delivery journal for receipt checks.

## Private connections

Both phone channels use Personal’s Connections screen. Text “Connect Google Drive” or “Connect Zoho Mail” for a link to the right setting. Google Drive uses the native file metadata grant. Personal can reuse the installation’s Gmail OAuth client and callback, but the owner approves a separate Drive grant.

Zoho Mail uses the existing read-only Kageha extension. On each instance where it is offered, register the trusted Zoho Mail MCP executable under the name `zoho-mail`, with `KAGEHA_ZOHO_READ_ONLY=1` and environment inheritance disabled. Users then authorize their mailbox using a Zoho Self Client in the private desk. It starts disabled until the owner configures it.

## Instagram drafts and task recovery

Ask Kageha to post a finished carousel from its conversation. Kageha reuses the saved slides in order and sends a private review link. Review the caption, images, and destination account in that draft, then tap **Publish to Instagram** once. The gateway resumes approved work across restarts. When Instagram verifies the result, Kageha replies with the post link in the originating chat.

Reply directly to the delivered carousel to identify which slides to stage.
Kageha uses the saved caption from that delivery when it can verify the source.

Deploy the gateway, Personal frontend and hub together. The authenticated preview is private to the desk. The hub's separate JPEG route needs to be reachable without cookies or an interstitial so Meta can fetch the approved files before the links expire. Use a test account for the first approved publish.

Set `harnessRepair` in the gateway profile to enable maintenance dispatch. Provide a separate loopback Kageha backend `origin`, its `tokenFile`, a dedicated review `session`, and the running source commit as `build`. Optionally set `agent` to the maintenance backend's restricted worker profile. Run that backend with a clean Kageha Git checkout, synthetic data, and a separate account or isolated OS environment with no access to the live profile. Use only the model and local development tools needed for repairs. The gateway schedules one fixture-based worktree job per known defect and source commit. Review its diff and tests before merging.

## Verify

```sh
KAGEHA_LOOP_BIN="$PWD/target/release/kageha-loop" npm --prefix integrations/personal test
```

Use `npm --prefix integrations/personal run test:all` for the full suite. Build `kageha-loop`, `kageha-personal`, and `kageha-browser` into `target/debug`, or set their corresponding `KAGEHA_*_BIN` variables. Put PostgreSQL tools and FFmpeg on `PATH` and set `CHROMIUM_BIN` if the reservation fixture needs a different browser path.

Run `KAGEHA_LOOP_BIN="$PWD/target/release/kageha-loop" node crates/kageha-loop/tests/scheduled_jobs_e2e.mjs` from the repository root to check recurring jobs across WebUI, backend restarts, and the simulated iMessage bridge.

The Personal suite exercises admission and steering against an isolated real Rust backend while one turn is occupied for sixty seconds. Carrier tests use signed local callbacks and a simulated recipient. For live acceptance, use a designated recipient on the enrolled account and check the reply and carrier receipt. Uncertain sends after a crash stay recorded for reconciliation.

To exercise browser approval and delivery from both WhatsApp and the web UI, run these commands from the repository root. The test starts disposable Chromium profiles, a Rust backend, a browser daemon, and the personal gateway. A local socket stands in for the linked phone. Set `KAGEHA_CHROMIUM` to your Chromium executable if it differs from the default macOS Chrome path.

```sh
cargo build --release -p kageha-loop -p kageha-browser
npm --prefix integrations/personal ci
npm --prefix integrations/whatsapp-qr ci
npm --prefix frontend ci
npm --prefix frontend run build
KAGEHA_BROWSER_BIN="$PWD/target/release/kageha-browser" npm --prefix integrations/personal run test:browser
```

### Link the owner's existing WhatsApp or iMessage account

For WhatsApp self-chat, run `npm --prefix integrations/whatsapp-qr ci` from the repository root, set `whatsappSelfChat` to true in the private profile, and restart the gateway. Open `whatsapp-device/pair.html` in the instance directory on the Mac. Scan it from **Linked devices → Link a device** in WhatsApp. The private page refreshes the code and shows connection status. You can send a document or photo up to 16 MiB with a caption, or send the file first and your instructions in the next message. In **Message yourself**, send ordinary text such as `hi` or `status`. The `Kageha:` prefix is optional. Replies use the same self-chat. Store the device directory with the same protections as the private profile.

For iMessage self-chat, set `selfChat` to true, `owner` to the exact Messages address, and `chatId` to 0 in the private bridge configuration. Set `macOwner` to the same address in the gateway. The listener resolves the direct iMessage conversation and processes new outgoing messages starting with `Kageha:`. If the conversation is new, create it first and send the command after the listener connects. The bridge needs Messages database access and macOS permission to send through Messages.

### Agents and results on messaging channels

If WhatsApp and iMessage run in separate personal gateways for the same owner, set `messagingWorkspace` on the second gateway to the first gateway's Rust workspace. Set `origin` to the workspace backend URL and `tokenFile` to the owner's private workspace token file. New WhatsApp and iMessage conversations then use that workspace's model settings, tools, skills and image providers. Each conversation keeps its session and delivers replies in its originating chat. Existing sessions and pending approvals stay on the backend that created them. Use `/new` to start a workspace conversation explicitly.

Set `mediaModel` to an available vision model to use it for turns with images, audio or video. Put this setting inside `messagingWorkspace` for a gateway connected to another workspace, or at the top level for the gateway's own backend. The backend extracts video frames and uses local transcription when available. Install the desired Kageha skill packages from `resources/skills` in the workspace's Skills settings. Both messaging channels use that registry and the workspace's normal tool permissions.

Set `permissionProfile` to `full` in the private `personal.json` to use Full access for interactive Personal requests. The default is `ask`. Scheduled work retains its per-action approval requirements.

The gateway uses the Rust harness’s normal session API and the registered artifacts in each completed turn. Text `/agents` for the directory or `/agent sterling draft a brief` to address a particular agent. A gateway can connect to your main Kageha instance in addition to the personal default. Set `agentBackend` to its origin and `agentTokenFile` to its private API token file. Follow-ups and artifact downloads use the backend that owns the task. If the shared server has no default model, set `agentFallbackModel` to a ready model ID for channel turns.

For Gemini Nano Banana, register a media provider on the personal Rust backend through its authenticated `POST /api/media-providers` endpoint. Use ID and protocol `gemini`, base URL `https://generativelanguage.googleapis.com/v1beta`, and set `models.image` to an enabled image model such as `gemini-3.1-flash-image`. Supply the Google API key through the private setup request. The backend stores it in the credential vault. Agents can then call `generate_image` and the resulting image uses ordinary attachment delivery.

Completed outputs arrive as WhatsApp images, audio, video, or named documents, depending on the format. Markdown includes a chat preview. The Mac bridge sends iMessage attachments, carrier WhatsApp uses media URLs, and SMS receives download links. Send `/files #9` to retrieve the files from an earlier task. Individual files up to 64 MiB are supported.

For phone-accessible webpages, have the agent create self-contained HTML in `outputs/`. Set `shareOrigin` to a dedicated HTTPS origin and `sharePort` to its loopback upstream port, forwarding only that listener. Alternatively, set `quickShareTunnel` to true and run `node integrations/personal/service.mjs install-share ~/.kageha-personal` with cloudflared installed. The tunnel has its own result-only listener. Anyone who has an individual link can open it while the instance is online. A quick tunnel gets a new hostname when its process restarts. Send `/files #N` for a fresh link, or use a fixed origin for stable links.

## Hosted invite beta

For a loopback text API using Messages on your Mac, see the [local iMessage API](IMESSAGE_API.md).

For verified iMessage onboarding, dedicated owner instances, the errand journal and private result pages, follow the [hosted concierge setup](../../crates/kageha-personal/README.md).

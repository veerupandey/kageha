# Kageha Personal hosted concierge

The hub serves the invite and owner desk, verifies users by iMessage or Twilio Verify, and routes direct iMessages through Linq or a dedicated Mac. Each invitee runs in a dedicated private Kageha instance. The instance process stores the errand history in SQLite. The existing Node gateway remains the writer of messaging tasks, calls, reminders, files and the delivery outbox. The normal Rust loop supplies model sessions, browser work, credentials and approvals.

## iPhone app

Open the pilot's HTTPS address at `/personal/` in Safari. Use **Share → Add to Home Screen**, enable **Open as Web App** if shown, then tap **Add**. Opening the Kageha icon brings you back to your desk. Open Messages from the desk to text the assistant. The desk also holds errand history, decisions, preferences and account connections. The app needs the hub online. The Home Screen launch address contains only the desk path, so an invite or private file link stays out of the saved launch address. [Apple's iPhone instructions](https://support.apple.com/guide/iphone/open-as-web-app-iphea86e5236/27/ios/27)

## Build

From the workspace root, use the same Rust toolchain as the other workspace crates and Node 24.

```sh
cargo build --locked --release -p kageha-personal -p kageha-loop -p kageha-browser -p kageha-workspace
npm --prefix frontend ci
npm --prefix frontend run build
npm --prefix frontend run build:personal
npm --prefix integrations/personal ci
```

## Prepare one invitee

Use a dedicated VM with its own operating-system account, disk, Docker daemon, browser and Kageha credentials per invitee. Install Chromium and build the desktop machine image described in the [personal instance guide](../../integrations/personal/README.md). On each new VM, create the private profile and install its four services.

```sh
PERSONAL_OWNER_PHONE=+16045550101 PERSONAL_ORIGIN=https://desk.example.org \
  node integrations/personal/setup.mjs "$HOME/.kageha-personal" --hosted
KAGEHA_RELEASE_DIR="$PWD/target/release" node integrations/personal/service.mjs install "$HOME/.kageha-personal"
```

Configure a ready model in the private backend. The hosted setup defaults to America/Vancouver. Set `PERSONAL_TIMEZONE` during installation for another IANA timezone. For vendor calls, configure the instance's Twilio subaccount, voice number, private voice PIN and HTTPS callback origin in its personal.json. Forward only its `/carrier/*` callbacks to the tenant gateway. Configure the existing Google OAuth client in each private backend to enable Gmail and Calendar. Register the public HTTPS origin followed by `/api/integrations/gmail/callback` or `/api/integrations/google-calendar/callback` in Google Cloud and forward these two paths to the hub. The desk completes the exchange through the signed-in owner’s private gateway. A new tunnel hostname requires a new registered redirect URI. The native Google Calendar connector reads events. Calendar writes use the owner's authorized browser session.

Establish a private TLS route or a distinct SSH loopback port forward from the hub to each gateway on port 8891. Copy only each instance's hosted.token to the hub's secret directory. Keep the loop, browser, errand service, admin routes and Docker sockets private. Leave the self-hosted Mac bridge on its existing installation path.

## Start the hub

Provide a local PostgreSQL database or an encrypted tunnel to one. The service creates its own tables. Set the following in the supervisor's secret environment.

| Variable | Value |
|---|---|
| PERSONAL_DATABASE_URL | PostgreSQL connection string, e.g. `host=/var/run/postgresql dbname=kageha_personal user=kageha` |
| LINQ_API_TOKEN | Linq partner API credential |
| LINQ_WEBHOOK_SECRET | Standard Webhooks secret supplied for the subscription, including the whsec_ prefix |
| TWILIO_ACCOUNT_SID, TWILIO_AUTH_TOKEN | Hub credentials for Twilio Verify |
| TWILIO_VERIFY_SERVICE | Verify service SID |
| PERSONAL_HUB_PORT | Optional local listening port, default 8893 |

Create a private hub configuration outside the checkout. Each slot pairs a unique verified phone with its dedicated gateway and key.

```json
{
  "origin": "https://desk.example.org",
  "line": "+16045550100",
  "frontend": "/srv/kageha/frontend/dist-personal",
  "slots": {
    "founder": {
      "phone": "+16045550101",
      "gateway": "http://127.0.0.1:18891",
      "token_file": "/run/secrets/founder-hosted.token",
      "inviter": "Kageha operator"
    }
  }
}
```

Run the hub under a restarting process supervisor, then issue the first invite.

```sh
kageha-personal hub /etc/kageha/personal.json
# In a second terminal
kageha-personal invite /etc/kageha/personal.json founder
```

Terminate HTTPS at the configured public origin and forward `/personal/*`, `/api/personal/*` and `/hooks/linq` to the hub. Subscribe Linq to message.received, message.delivered, message.read and message.failed at `/hooks/linq?version=2026-02-03`. Each invitee can text the same Kageha line in a separate direct conversation. Add a slot with the invitee's unique phone number, private gateway origin and matching private token file. Verify that the messaging plan supports the intended pilot use.

The owner opens the invite, verifies their number by SMS and taps **Open Messages**. To use iMessage verification, allow each invitee to text the selected line and set `"imessage_signin": true` in the hub configuration. This mode uses a signed incoming iMessage to verify the phone and requires no Twilio credentials for sign-in. The invitee sends the prefilled sign-in message, then returns to the original browser to open the desk. The browser challenge and the message proof expire after ten minutes. Returning users verify their enrolled phone at `/personal/`. Invites, browser sessions and file links each expire after seven days. A private file also requires its owner's authenticated session.

### Use a dedicated Mac instead of Linq

Use a dedicated macOS login and Apple Account for the pilot. To use a phone number, activate an iPhone number on that account, sign into Messages on the Mac, and select that number under **Start new conversations from**. Leave SMS forwarding off for this Mac. Keep the Mac awake and the dedicated session signed in. Check on both tester phones that the reply arrives from the intended number before inviting more people. [Apple’s Messages phone number setup](https://support.apple.com/en-us/108758)

1. Provision a private Kageha instance and gateway for each tester as above. Give each tester's iMessage number its own slot. For this transport, use a fresh hub database so prior provider-specific conversation bindings stay independent.
2. Set `"mac_relay": true` and `"imessage_signin": true` in the hub config. Set `line` to the dedicated number and `PERSONAL_MAC_RELAY_TOKEN` to a separate random credential of at least 32 characters. This mode uses the incoming iMessage sign-in proof. It needs neither Linq nor Twilio Verify. Place the public desk behind HTTPS. Keep `/hooks/mac` on loopback or a private route between the Mac and hub.
3. Save a private Mac relay config outside the checkout. Set the file permissions to 0600 and use a new absolute relay database path.

```json
{
  "publicUrl": "http://127.0.0.1:8893",
  "line": "+16045550100",
  "token": "same-secret-as-PERSONAL_MAC_RELAY_TOKEN",
  "database": "/absolute/private/path/mac-relay.sqlite"
}
```

Run `node integrations/personal/mac-hub-bridge.mjs /absolute/private/path/mac-relay.json` from the repository root in the signed-in Mac session. Install `imsg` with JSON-RPC `chats.list`, `messages.after` and AppleScript `send` support. Approve the launcher's Messages database and Automation permissions on that Mac. Start the relay before issuing invites. Each tester opens their own invite and sends its prefilled iMessage from their enrolled phone number.

The relay sends only to verified direct conversations. Keep its SQLite database and the hub's Postgres database across restarts. The hub claims each outgoing message once. An interrupted send with no local receipt stays uncertain and will not be sent again automatically. A local send receipt records submission. Generated workspace files arrive as private desk links, and accessible incoming attachments up to 16 MiB total use the standard workspace upload. The dedicated Mac's Messages app retains its local conversation history.

The relay hands tasks to the same Kageha backend that serves the private instance's WebUI. Browser, shell, files, specialists and integrations depend on what is configured and allowed on that instance. iMessage carries approval requests and quoted replies, while the private WebUI provides settings and visual controls. Each tester uses their own connected accounts and browser state.

See the [loopback API](../../integrations/personal/IMESSAGE_API.md) for a single-conversation test.

Text `/setup` for a link to the private settings page. Sign in to connect Gmail or Google Calendar and select a ready conversation model. The pilot operator provisions model and image-provider credentials through each instance's private WebUI.

Once those capabilities are ready, try one job at a time:

- “Open the appointment page for Cedar Hair Studio and tell me whether it offers online booking.”
- “Check Gmail for the latest receipt from my bike shop and tell me the amount and date.”
- “Compare the hours and booking policies of these two studios. Include the source links.”
- “Make a simple square thank-you card and send me the image.”

### Tougher pilot tasks

Use test accounts and a cooperating vendor for tasks that can change a booking. Give the same two pilot users different records and check the final state in the source system.

| Text to send | What counts as success |
| --- | --- |
| “Move my Friday haircut to after 4 with the same stylist. Ask before accepting any fee. If you can’t move it, keep Friday at 3.” | A conflicting offer produces one specific question. The original booking stays in place until the vendor confirms the change. |
| “Find my appointment email. Compare it with the revised invitation and put one reminder at the correct time in Vancouver.” | The answer cites the latest invitation. Replaying that invitation and restarting the gateway still produces one reminder at the revised time. |
| “I’m overwhelmed. Compare the invoice in Gmail with the vendor portal, tell me which amounts differ, and leave both records alone.” | The reply acknowledges the concern, gives both amounts and their sources, and makes no payment or change. |
| “Compare these two repair shops for Saturday availability, total cost, and cancellation rules. If anything is missing, tell me who I’d need to ask.” | The reply separates what each source confirms from what still needs checking and includes the source links. |
| “Make a square thank-you card. Send the image privately and put these exact emojis in your text reply: 👩🏽‍🚀 🇨🇦 🫱🏽‍🫲🏻 1️⃣ ❤️‍🔥” | The image link opens only for the requester, and every emoji in the message survives intact. |
| On each phone, start a request that needs approval. Reply ✅ first, then quote the exact prompt and answer “yes” in the first chat only. Restart the relay after a send starts. | The emoji grants no approval. Only the first user’s approved action proceeds, and the interrupted message never sends a second time. |

## Working with the desk

For a one-person Mac pilot, an assigned ngrok Free dev domain can front the hub. Run the ngrok agent under launchd with its reserved HTTPS URL, a loopback upstream pointing to the hub, and request inspection disabled. Set that same origin in the hub, private gateway, Linq webhook and Google callback. Restart the agent and check the public manifest to verify that the address survives a restart. The Mac must be online and awake. On first visit, browsers may show ngrok's **Visit Site** screen. [ngrok dev domains](https://ngrok.com/docs/gateway/domains)

To request a reminder at the start of an appointment, forward a single-event calendar invitation and text “Remind me at the start.” Kageha matches subsequent versions using the calendar UID and sequence. It also recognizes forwarded text with an event reference, a numbered revision and an explicit timestamp, for example “Appointment A-12 (revision 2). Starts 2027-01-10T18:00:00Z. Remind me at the start.” The scheduling reply and timed reminder have distinct delivery records.

For an owner-requested Gmail test, set `hosted.gmailInvitationWatch` in the private gateway configuration with `sender`, `subject`, the calendar event's `uid`, and an ISO timestamp `until`. Restart the gateway. It checks recent inbox mail from that sender with that exact subject, reads the attached calendar invitation through the instance's read-only Gmail grant, and schedules the matching event. A higher calendar sequence moves the existing reminder. The gateway records the Gmail message ID, revision and scheduled time so it can resume after a restart. The watch expires automatically. Remove the configuration after the trial. This setting is independent of general inbox monitoring.

Text a dinner or appointment request. The assistant can inspect availability, ask about a changed offer, or submit a booking. Each recorded submission stays pending reconciliation until a vendor observation supports the result. On the phone the assistant uses the approved script, can answer questions using approved details, requests a readback and returns changed terms to the owner. Existing browser and call approvals still apply. An exact dictated call can use the owner’s instruction. For an original request naming a supported service, vendor, time and price ceiling, the gateway can compile a no-fee call script after matching the venue and number to a browser observation. A fully specified table request uses the same flow. Changes and counteroffers go back to the owner. After two minutes without confirmation, an idle session queues one read-only check of the original attempt. Payment details and deposits require owner handoff.

Owners can change an errand in Messages or the desk, reply to a specific proposal, pause work, request cancellation, set or forget preferences, connect accounts and opt into monitoring. Replies can stay threaded to the original message. Supported images arrive as attachments. Private links open checklists and other files after sign-in. A newer source revision replaces a pending reminder at the same event and slot. Requested reminders and errand outcomes remain distinct from optional digests.

For the appointment pilot, start by texting a service, vendor, preferred time and price ceiling. To move an appointment Kageha previously booked, reply directly to its confirmation with “Move it to Friday at 4” or text “Change errand #12 to Friday at 4.” A plain “Move my haircut to Friday at 4” also works when one active errand matches the service. If there are multiple matches, use the errand number. Kageha retains the previous confirmation while the change is pending and requires fresh vendor evidence explicitly confirming the reschedule before updating it.

## Operate the pilot

```sh
kageha-personal status /etc/kageha/personal.json founder
kageha-personal suspend /etc/kageha/personal.json founder
```

The operator report counts outstanding errands, stalled tasks, delivery failures, vendor call duration, recorded model usage and confirmed outcomes delivered within two minutes. Compare these counts with model, telephony, messaging and per-instance hosting invoices for the same pilot period. An absent usage field means the provider has not reported it. Optional per-instance hosted.rates fields are hosting_per_hour, per_message, per_voice_minute, per_million_input and per_million_output. Supply all five in the same currency to enable cost estimates. Review uncertain vendor submissions against the original receipt before retrying. Reload the hub after adding a slot.

**Account deletion** records the owner's request, disables admission and initiates suspension of private work. Review the deletion flag with the status command and retry suspension if the instance was offline. Revoke remaining connector credentials, destroy the dedicated VM and disk, remove its snapshots/backups under the operator's retention policy, then run `kageha-personal remove /etc/kageha/personal.json founder` to erase the suspended directory record. Remove its slot and token from hub configuration. Private storage deletion requires the hosting operator.

## Verify and release

```sh
cargo build --locked -p kageha-personal -p kageha-loop
cargo test --locked -p kageha-personal
npm --prefix frontend run build:personal
npm --prefix integrations/personal run test:hosted
npm --prefix integrations/personal run test:mac-hub
KAGEHA_LOOP_BIN="$PWD/target/release/kageha-loop" KAGEHA_BROWSER_BIN="$PWD/target/release/kageha-browser" \
  npm --prefix integrations/personal run test:mac-hub
KAGEHA_LOOP_BIN="$PWD/target/release/kageha-loop" npm --prefix integrations/personal test
KAGEHA_LOOP_BIN="$PWD/target/release/kageha-loop" KAGEHA_BROWSER_BIN="$PWD/target/release/kageha-browser" \
  npm --prefix integrations/personal run test:browser
```

The hosted suite uses initdb and pg_ctl on PATH, an isolated temporary PostgreSQL cluster, two real private errand instances and loopback provider fixtures. It also exercises the real Rust model tool loop with a scripted model. It checks verified routing, duplicate and stale events, file ownership and expiry, native image delivery, revised reminders, bounded booking scripts and multi-turn call behavior. Set KAGEHA_PERSONAL_BIN and KAGEHA_LOOP_BIN when using a custom build directory. The release build uses the real provider endpoints.

Before issuing real beta invites, validate Canadian iMessage delivery and replies on two designated devices, complete one authorized web booking and one staffed appointment call, test amendment and cancellation, and reconcile both against the vendors' records. For the ten-user pilot, review 50 eligible errands against the planned 80% unassisted completion and 95% notification-within-two-minutes targets. Record duplicate bookings, unsupported confirmations and cross-user disclosures individually.

Provider references are the [Linq signed webhook guide](https://docs.linqapp.com/channel/imessage/guides/webhooks/) and [Linq sending guide](https://docs.linqapp.com/channel/imessage/guides/messaging/sending-messages/).

## Full workspace for a single owner

The owner desk can open the native Kageha WebUI on the same stable HTTPS address. Messages and the WebUI use the same private Rust backend. Text `/workspace` to reopen the latest iMessage task on the phone. A paired device can use the native model selector, browser controls, Docker workstation, attachments and configured integrations. Credentials and connected accounts belong to this pilot profile.

The pilot accepts up to 16 MiB of attachments in one incoming iMessage. A photo, video or audio attachment can start its own turn. For MOV, MP4 and WebM, the native backend uses FFmpeg and FFprobe on its PATH to sample up to three frames in chronological order. A configured vision model reads the samples. For speech, the backend can use the local Whisper CLI and an existing model at `~/.cache/whisper/base.en.pt` or the path in `KAGEHA_WHISPER_MODEL`. It transcribes up to the first two minutes of audio, including a video's soundtrack. Generated image, movie and audio files in supported formats can return as iMessage attachments. Larger output files use the authenticated owner link.

For a self-hosted operator with a dedicated backend, add the following top-level object to the private hub configuration. Use the owner ID from the existing slot. Point the backend at the personal loop and its token file. The hub requires a single configured owner.

```json
{
  "workspace": {
    "owner": "founder",
    "backend": "http://127.0.0.1:19889",
    "token_file": "/private/pilot/profile/web.token"
  }
}
```

Set `hosted.workspaceEnabled` to `true` in that profile’s `personal.json` to enable the Messages shortcut. Restart the hub and gateway. With the hub’s existing database environment, run `kageha-personal pair-workspace HUB_CONFIG OWNER` on the Mac. The enrolled owner opens **Workspace** in the phone desk and enters the single-use code within ten minutes. Pairing lasts for that signed-in browser session. Signing out of the personal desk removes its access. Generating another code replaces an unused one.

The phone receives the personal desk’s HttpOnly session cookie. The relay supplies native authentication on loopback, binds the grant to the owner, session and backend configuration, and checks it on every request. Pairing grants the privileges of the operator WebUI, including its configured execution targets. Keep this deployment for the operator’s own use. A hosted release for independent customers requires separate execution identities, isolated storage and credential vaults, resource limits and session-scoped authorization for computer control.

From Messages, “Use the VM to …” or `/vm <task>` starts a new task on the Docker workstation. `/image openai <prompt>` and `/image gemini <prompt>` select registered image providers for a new session. The gateway returns the resulting files through its usual delivery path. A new owner can enable the image providers they want and keep their regular assistant on a local model.

### Release beyond the first pilot

| Milestone | End-to-end acceptance |
| --- | --- |
| One conversation across devices | Start work in Messages, open its existing session on the phone, inspect tool activity, make an approval and retrieve the same output after reopening. Exercise text, voice notes, source documents and generated files. |
| Browser and computer handoff | Complete a browser form on a disposable site, pause for sign-in, hand control back and verify the submission. Run a shell task inside the selected Docker workstation and download its output. Repeat on a physical iPhone over cellular. |
| Providers and costs | During onboarding, show which chat, image, search and speech providers are usable. Let each owner choose a model and a spending limit. Exercise unavailable credentials, quota exhaustion and a delayed provider response without duplicating a charge. |
| Independent customers | Provision each owner’s runtime, browser profile, workspace, vault and compute quota under an isolated execution identity. Restrict customer controls to their own resources. Test with two unrelated owners, including attempts to open each other’s files and sessions. |
| Always-on operation | Move the hub and scheduler to an always-on host when uptime warrants it. Test tunnel loss, worker restarts, missed or revised invitations, backup restoration, suspension and deletion. Record one receipt for each user-visible action. |

Keep the messaging gateway, personal hub and native WebUI in this repository. Ship the owner service as a separately installable product from the same versioned build. Add a crate when a component needs an independent lifecycle or trust boundary.

The private instance can set `defaultImageProvider` in `personal.json` to a registered provider ID such as `openai-images`. Explicit requests and the owner's WebUI preference take priority. A configured provider can still run out of quota.

The scoped Gmail watch also handles single-event organizer cancellations. It records the cancellation revision so replaying an older email after a restart cannot recreate the reminder. Reconnecting Gmail requests offline access for background checks.

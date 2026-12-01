# Local iMessage API

Run the API and Mac bridge on a signed-in Mac with Node.js 24 and `imsg`. Grant the bridge's launcher the Messages and database permissions required by [imsg](https://imsg.sh/). The API binds to loopback and handles text and native attachments in a single paired conversation.

Keep both config files in a private directory and give them mode 0600. Generate two distinct random tokens with `openssl rand -hex 32`. Use new database paths for this setup and keep those two databases together across restarts.

`api.json`

```json
{
  "port": 8894,
  "owner": "your-messages-address",
  "database": "/absolute/private/path/api.sqlite",
  "apiToken": "replace-with-first-token",
  "bridgeToken": "replace-with-second-token"
}
```

`bridge.json`

```json
{
  "publicUrl": "http://127.0.0.1:8894",
  "owner": "your-messages-address",
  "selfChat": true,
  "chatId": 0,
  "selfChatPrefix": "KagehaAPI:",
  "database": "/absolute/private/path/bridge.sqlite",
  "token": "replace-with-second-token"
}
```

For self-chat, use your exact Messages address and start an existing conversation with yourself before launching the bridge. Text yourself `KagehaAPI: hello` to add an inbox entry. API sends in self-chat start with `Kageha Personal ·`, so they do not enter the inbox. For a paired direct conversation, set `selfChat` to false and use that conversation's numeric ID from `imsg chats --json`. Set `owner` in both files to that contact's exact sender address. Start with a conversation you control.

Run these from the repository root in separate terminals.

```sh
node integrations/personal/imessage-api.mjs /absolute/private/path/api.json
node integrations/personal/mac-bridge.mjs /absolute/private/path/bridge.json
```

Use the API token as a bearer token on `/v1/*` routes.

| Method and path | Behavior |
| --- | --- |
| `POST /v1/messages` | Enqueue `{"text":"hello"}` with an `Idempotency-Key` header of 1–128 ASCII letters, digits, underscores, or hyphens. The key is the message ID. First submission returns 202. Repeating it returns the existing message. Reusing the key with a different payload returns 409. |
| `GET /v1/messages/:id` | Read `queued`, `submitted`, `unknown`, or `failed`. Submitted means Messages accepted the local send command. |
| `GET /v1/inbox?after=0` | Read up to 100 inbound messages after the given cursor. Store the returned `next` cursor after processing the page. |
| `GET /v1/status` | Read the last time the bridge polled for outgoing work. |

Run one bridge per API database and retain its separate bridge database. The bridge writes an outbound effect before invoking Messages. When a restart finds an interrupted send, it reports `unknown` and suppresses resending the same message ID. Check Messages before choosing whether to submit a new ID. Losing the bridge database also loses the information needed to resolve in-flight sends. This API has no recipient delivery confirmation.

### Receive a video and reply with an image

An assistant needs a loopback origin and API bearer token. Keep the bridge credential in the relay. For self-chat, send a clip with the prefix in its caption, e.g. `KagehaAPI: take a frame`. A paired direct chat accepts attachment-only messages. The inbox returns the stripped caption and an `attachments` array. Each entry has `name`, `mime`, `size` in bytes, and a relative `url`. Download the bytes at that URL with the same bearer token. The pilot accepts up to eight incoming attachments totaling 16 MiB per message.

To reply, POST the following JSON to `/v1/messages` with an `Idempotency-Key`. Supply actual file bytes encoded as base64 in `data`. The bridge targets the paired Messages conversation and sends the file as a native attachment. `reply_to` refers to an inbound message ID in this inbox. The reply appears as a new bubble in the original conversation.

```json
{
  "reply_to": "<inbound-message-id>",
  "attachment": { "name": "frame.png", "mime": "image/png", "data": "<base64>" }
}
```

The separate FFmpeg example client reads one video from the public API and posts a grayscale PNG. Its private client config has only `origin` (e.g. `http://127.0.0.1:8894`) and `apiToken`. Pass the inbox sequence number of the video. Rerunning it for the same input uses the same idempotency key.

```sh
node integrations/personal/video-frame-reply.mjs /absolute/private/path/client.json 1
```

This client works entirely through HTTP. The current standalone transport is the local Mac. Linq and WhatsApp use their own Kageha Personal adapters. The Mac bridge and Personal hub relay share the attachment reader. Keep the SQLite databases private as they retain the inbox and outgoing attachment bytes across restarts.

Run the recovery and media test on macOS with `node --test integrations/personal/imessage-api.test.mjs`. It runs the real API and bridge against a local Messages fixture and kills the bridge while a send is in progress.

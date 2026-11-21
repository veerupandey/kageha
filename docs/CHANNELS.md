# Messaging channels

Kageha binds incoming Telegram and external messaging gateway events to saved tasks. It
deduplicates incoming events and delivers results through the originating
conversation.

## Guided setup

**From the Web UI (recommended):** open **Settings → Channels**. Paste your
Telegram bot token directly in the browser — no terminal needed. Credentials are
stored encrypted on the server (the same store used for Gmail/GitHub/Phone).
Each channel card shows connection status and a **Test connection** action where
supported.

If a channel changed since you opened Settings, Disconnect refreshes the card
so you can review the current connection before trying again.

## Telegram

Create a bot with `@BotFather`. Save the token and your allowed sender IDs in **Settings → Channels → Telegram**.

The adapter uses polling. Choose **Test connection** to verify the bot and
open its Telegram chat. If another listener or webhook is using it, use a
bot dedicated to this workspace. For private task handoff, allow a single
Telegram sender ID. Open the bot from that account and tap **Start**. The bot
confirms the link in Telegram and Channels updates automatically. The
verified bot link is still available when you reopen Settings. Use Telegram’s
Reply action on the bot’s question to answer it, or on a result to request a
revision.
Tasks started in Telegram can use these replies without a public HTTPS
endpoint. Set `KAGEHA_HANDOFF_ORIGIN` to that workspace's HTTPS address to
include an optional Web link in Telegram updates.

Each bot keeps its own inbox position and conversation history. Saving
settings for the same bot and allowed Telegram account keeps its pairing and
its existing reply links, including when the token is reissued. Changing the
bot, Telegram endpoint, or allowed account requires a new private pairing.
Pairing a different bot starts a separate conversation and reads that bot's
pending messages.
After a long idle period, Kageha reads the unconfirmed queue again and
continues in the same conversation. Telegram retains pending updates for
up to 24 hours. [Telegram Bot API](https://core.telegram.org/bots/api#getting-updates)

## Phone calls (Twilio)

Configure a compatible gateway in **Settings → Channels → Phone**. [Phone and voice](TELEPHONY.md)

## Keeping channels running

The Rust host starts the enabled channel listeners. Use **Settings → Channels** to check the saved configuration and connection status. External gateways run under their own supervisor.

For an explicitly configured HTTP gateway, Kageha saves the inbox position
with the admitted task. Editing the connection keeps that position while
the endpoint and credential match. Changing either starts a separate inbox
and conversation. Existing task links remain accessible in Kageha.

Test connection checks whether the gateway responds. The connection badge
shows whether its inbox is working and updates as the listener retries.
Each channel polls independently, so a slow gateway leaves the other
listeners available.

A task that pauses for a saved question keeps the original Work Inbox entry
and task link through a host or runtime restart. Reply to the original
question in the paired conversation. Kageha records the answer on that
question, starts a linked turn, and sends the result to the same conversation.
When workspaces share an external gateway, Settings shows the linked
devices for that workspace. **Continue in…** offers external messaging handoffs
only after the gateway verifies the task in the workspace where it sends replies.
Canceling the task closes the question. Update the host and standalone runtime
together so both support saved replies.

## Media and safety

- Outbound attachments must belong to the completed turn and still match their
  saved checksum.
- Duplicate inbound events are ignored before starting an agent turn.
- Per-peer turns are serialized so two messages cannot mutate one session at
  the same time.
- Channel turns do not auto-approve risky tools. Approval-required work is
  reported back as blocked and should be continued from the Web UI or CLI.
- Sender access in Settings is deny-by-default. Use **Allow everyone** only
  for controlled tests.

## Current limitations

- Telegram supports text replies.
- Rich canvas and live Preview interactions remain in the Web UI.

## Adding a channel

`crates/kageha-loop/src/native_channels.rs` owns the WebUI configuration contract and native dispatch. `frontend/src/components/ChannelsSettings.tsx` renders the fields and callable features reported by that contract. Keep delivery receipts and inbound message deduplication in the carrier adapter. Add a disposable adapter fixture that exercises the real host route, approval behavior, and restart recovery.

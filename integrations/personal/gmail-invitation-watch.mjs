import { atomic } from "./assistant.mjs";
import {
  invitationMessage,
  scheduleInvitation,
} from "./invitation-message.mjs";

// A short-lived owner subscription to one event. Mail contents cannot start
// subscriptions or change their scope. The inbox-wide monitor is independent.
export function gmailInvitationWatch(db, cfg, api) {
  const watch = cfg.hosted?.gmailInvitationWatch;
  if (!watch) return () => {};
  if (
    !watch.uid ||
    !watch.sender ||
    !watch.subject ||
    !Number.isFinite(Date.parse(watch.until))
  )
    throw Error(
      "A Gmail invitation watch needs an event UID, sender, subject and expiry.",
    );
  db.exec(`CREATE TABLE IF NOT EXISTS gmail_invitation_receipts(
    uid TEXT, message TEXT, revision INTEGER, due INTEGER, PRIMARY KEY(uid,message))`);
  let busy = false,
    next = 0;
  return async function poll(now = Date.now()) {
    if (busy || now < next || now >= Date.parse(watch.until)) return;
    busy = true;
    next = now + 15000;
    try {
      const seen = db
        .prepare(
          "SELECT message FROM gmail_invitation_receipts WHERE uid=? ORDER BY rowid DESC LIMIT 20",
        )
        .all(watch.uid)
        .map((row) => row.message);
      const { messages } = await api(
        "/api/integrations/gmail/invitation-mail",
        {
          sender: watch.sender,
          subject: watch.subject,
          seen,
        },
      );
      for (const message of messages) {
        const file = {
          name: "invite.ics",
          mime: "text/calendar",
          bytes: Buffer.from(message.calendar, "base64url"),
        };
        const event = invitationMessage(
          "",
          [file],
          (uid) => uid === watch.uid,
          Date.now(),
        );
        if (!event || Date.now() >= Date.parse(watch.until)) continue;
        atomic(db, () => {
          // A subscription accepted in Messages supersedes the original configured watch.
          if (db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='followed_events'").get()
              && db.prepare("SELECT 1 FROM followed_events WHERE organizer=? AND uid=? AND state<>'offered'").get(watch.sender.toLowerCase(),watch.uid)) return;
          if (
            db
              .prepare(
                "INSERT OR IGNORE INTO gmail_invitation_receipts VALUES(?,?,?,?)",
              )
              .run(watch.uid, message.id, event.revision, event.due).changes
          ) {
            scheduleInvitation(db, event, cfg.timezone || "UTC");
          }
        });
      }
    } catch {
      next = Date.now() + 30000;
      console.error(
        "Gmail invitation check unavailable. Will retry while the subscription is active.",
      );
    } finally {
      busy = false;
    }
  };
}

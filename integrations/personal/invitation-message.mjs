import ICAL from "ical.js";
import moment from "moment-timezone";
import { cancelInvitation, sourceReminder } from "./source-reminders.mjs";

// Handle explicit at-start reminders. Leave relative times, multiple events,
// and requests needing interpretation to the usual conversation.
export function invitationMessage(
  text,
  files,
  hasPendingReminder = () => false,
  now = Date.now(),
) {
  const requested =
    /\b(?:remind me|(?:text|send) me (?:one |a )?reminder)\b[^.!?\n]{0,45}\bat (?:its |the |the new |the revised )?start\b/i.test(
      text,
    );
  const forwarded =
    files.length === 1 &&
    /^(?:(?:updated|revised|cancelled|canceled) (?:invite|invitation)[.!]?)?$/i.test(text.trim());
  if (
    (!requested && !forwarded) ||
    /\b(?:cancel|don['’]t|do not|instead of|except|before|after)\b/i.test(text)
  )
    return null;
  let id, revision, due, title;
  let cancelled = false;
  if (files.length) {
    if (
      files.length !== 1 ||
      !(/\.ics$/i.test(files[0].name) || files[0].mime === "text/calendar") ||
      files[0].bytes.length > 256 * 1024
    )
      return null;
    try {
      const calendar = new ICAL.Component(
        ICAL.parse(files[0].bytes.toString("utf8")),
      );
      const events = calendar.getAllSubcomponents("vevent");
      if (
        calendar.name !== "vcalendar" ||
        events.length !== 1 ||
        !["", "PUBLISH", "REQUEST", "CANCEL"].includes(
          String(calendar.getFirstPropertyValue("method") || "").toUpperCase(),
        )
      )
        return null;
      const event = events[0];
      if (["rrule", "rdate", "recurrence-id"].some((k) => event.hasProperty(k))) return null;
      cancelled = String(calendar.getFirstPropertyValue("method")).toUpperCase() === "CANCEL"
        || String(event.getFirstPropertyValue("status")).toUpperCase() === "CANCELLED";
      if (!cancelled) {
        const start = event.getFirstPropertyValue("dtstart");
        if (!start || start.isDate || start.zone.tzid === "floating") return null;
        due = start.toUnixTime() * 1000;
      }
      id = event.getFirstPropertyValue("uid");
      revision = event.getFirstPropertyValue("sequence") ?? 0;
      title = event.getFirstPropertyValue("summary") || id;
    } catch {
      return null;
    }
  } else {
    const reference =
      /\b([A-Za-z0-9][\w.@-]{1,126})\s*\(revision\s+(\d+)\)/i.exec(text);
    const instants = text.match(
      /\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2})?(?:Z|[+-]\d{2}:\d{2})\b/gi,
    );
    if (
      !reference ||
      !/\b(?:invitation|appointment)\b/i.test(text) ||
      instants?.length !== 1
    )
      return null;
    id = reference[1];
    revision = Number(reference[2]);
    due = Date.parse(instants[0]);
    title = "Appointment " + id;
  }
  if (
    typeof id !== "string" ||
    !id.trim() ||
    id.length > 450 ||
    !Number.isSafeInteger(revision) ||
    revision < 0 ||
    revision >= Number.MAX_SAFE_INTEGER ||
    (!cancelled && (!Number.isSafeInteger(due) || due <= now)) ||
    ((cancelled || !requested) && !hasPendingReminder(id))
  )
    return null;
  return {
    id,
    revision,
    due: cancelled ? null : due,
    ...(cancelled && { cancelled: true }),
    title: String(title)
      .replace(/[\r\n]+/g, " ")
      .slice(0, 200),
  };
}

export function scheduleInvitation(db, event, timezone) {
  if (event.cancelled) return cancelInvitation(db, event);
  const prior = db
    .prepare(
      "SELECT revision,due,cancelled FROM source_reminders WHERE source=? AND slot='day_of'",
    )
    .get(event.id);
  if (prior?.cancelled && prior.revision >= event.revision)
    return "That reminder was cancelled.";
  if (prior?.revision === event.revision && prior.due !== event.due)
    return "Two copies of the same invitation revision give different start times. Which time did the organizer confirm?";
  const due = new Date(event.due).toISOString();
  const source = {
    id: event.id,
    revision: event.revision,
    slot: "day_of",
    timezone: "UTC",
    wording: event.title + " at " + due,
  };
  const reminder = "Reminder: " + event.title + " starts now.";
  const result = sourceReminder(
    db,
    { session: "", channel: "imessage" },
    { source, due, instruction: reminder },
    event.due,
    0,
    reminder,
  );
  const local = moment.tz(
    result.due,
    moment.tz.zone(timezone) ? timezone : "UTC",
  );
  const at =
    local.format("MMM D, h:mm A") +
    " (" +
    local.tz() +
    ", UTC" +
    local.format("Z") +
    ")";
  return result.cancelled
    ? "That reminder was cancelled."
    : event.title + " reminder set for " + at + ".";
}

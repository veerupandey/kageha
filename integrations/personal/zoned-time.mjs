import moment from "moment-timezone";

function zonedFormatter(instant, zone, options, locale) {
  const date = new Date(instant);
  const offset = -moment.tz.zone(zone)?.utcOffset(date.valueOf());
  // Node can ship older timezone rules than the gateway's bundled IANA data.
  // Use the offset at this instant for the civil conversion and let Intl localize it.
  let timeZone = zone;
  if (Number.isInteger(offset)) {
    const magnitude = Math.abs(offset);
    const hours = String(Math.floor(magnitude / 60)).padStart(2,"0");
    const minutes = String(magnitude % 60).padStart(2,"0");
    timeZone = magnitude === 0 ? "UTC" : `${offset < 0 ? "-" : "+"}${hours}:${minutes}`;
  }
  return {date,formatter:new Intl.DateTimeFormat(locale,{...options,timeZone})};
}

export function formatZonedInstant(instant, zone, options, locale = "en-CA") {
  const {date,formatter} = zonedFormatter(instant,zone,options,locale);
  return formatter.format(date);
}

export function zonedInstantParts(instant, zone, options, locale = "en-CA") {
  const {date,formatter} = zonedFormatter(instant,zone,options,locale);
  return formatter.formatToParts(date);
}

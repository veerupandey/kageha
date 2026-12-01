import { mediaLimit } from "./message-media.mjs";
import { instagramScreenshotIntent } from "./instagram-assets.mjs";

const recentSighting = 15 * 60_000;
const precedingOwnerMessage = `SELECT 'linq:'||id FROM hosted_inbound WHERE rowid<(
  SELECT rowid FROM hosted_inbound WHERE id=$carrier) ORDER BY rowid DESC LIMIT 1`;
const latestVisibleDelivery = `SELECT sent.id FROM outbox sent JOIN phone_delivery_times time ON time.id=sent.id
  WHERE sent.channel=$channel AND sent.state IN ('delivered','read')
  AND time.delivered BETWEEN $since AND $now
  AND NOT EXISTS (SELECT 1 FROM imessage_tapbacks a WHERE a.ack=sent.id AND a.outcome!='rejected')
  ORDER BY time.delivered DESC,sent.rowid DESC LIMIT 1`;

export function instagramLookupContinuation(text) {
  return typeof text === "string" && /^(?:please\s+)?(?:(?:find|locate)(?:\s+(?:it|this|that))?|look it up)[.!?]*$/i.test(text.trim());
}

export function instagramCaptionConfirmation(text) {
  return typeof text === "string"
    ? /^(?:(?:yes|yeah|yep|correct|right)[, ]+)?that(?:['’]s| is) the (draft|carousel|one)[.!]*$/i.exec(text.trim())?.[1]?.toLowerCase()
    : undefined;
}

export function instagramQuotedCaptionConfirmation(db, {id, channel, text, quotedReceipt}) {
  if (channel !== "imessage" || !id.startsWith("linq:") || typeof quotedReceipt !== "string" || !quotedReceipt ||
      !instagramCaptionConfirmation(text)) return false;
  return hasHostedArrivals(db) && !!db.prepare("SELECT 1 FROM hosted_inbound WHERE id=?").get(id.slice(5));
}

function hasHostedArrivals(db) {
  return db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hosted_inbound'").get();
}

function hasHostedDeliveryHistory(db) {
  return db.prepare(`SELECT count(*) AS tables FROM sqlite_schema WHERE type='table'
    AND name IN ('hosted_inbound','imessage_tapbacks')`).get().tables === 2;
}

export function recentInstagramDraftReview(db, {id, channel, messageTime, now = Date.now()}) {
  if (channel !== "imessage" || !id.startsWith("linq:") || !Number.isFinite(messageTime) ||
      messageTime > now + 5000 || !hasHostedDeliveryHistory(db)) return null;
  return db.prepare(`SELECT o.text FROM hosted_inbound arrival JOIN tasks t ON t.request=arrival.request
    JOIN instagram_requests staged ON staged.task=t.id
    JOIN outbox o ON o.id='result:'||t.id AND o.channel=t.channel
    JOIN phone_delivery_times delivered ON delivered.id=o.id
    WHERE t.channel=$channel AND t.state IN ('success','unverified') AND o.receipt IS NOT NULL
      AND $carrier=(SELECT id FROM hosted_inbound ORDER BY rowid DESC LIMIT 1)
      AND 'linq:'||arrival.id=(${precedingOwnerMessage})
      AND 'linq:'||arrival.id=(SELECT id FROM inbox WHERE channel=$channel ORDER BY rowid DESC LIMIT 1)
      AND delivered.delivered<=$sent AND o.id=(${latestVisibleDelivery})`).get({
        channel,carrier:id.slice(5),since:now-recentSighting,now,sent:Math.min(messageTime,now),
      })?.text ?? null;
}

export function initInstagramScreenshotSightings(db) {
  db.exec(`CREATE TABLE IF NOT EXISTS instagram_screenshot_sightings(
    message TEXT PRIMARY KEY, channel TEXT NOT NULL, draft TEXT NOT NULL, version TEXT NOT NULL)`);
}

export function recordInstagramScreenshotSighting(db, {id, channel, draft}) {
  db.prepare("INSERT OR IGNORE INTO instagram_screenshot_sightings VALUES(?,?,?,?)")
    .run(id,channel,draft.id,draft.version);
}

export function instagramScreenshotSighting(db, {id, channel, quotedReceipt, messageTime, now = Date.now()}) {
  if (channel !== "imessage" || !id.startsWith("linq:")) return null;
  const sighting = `SELECT s.draft AS id,s.version FROM instagram_screenshot_sightings s
    JOIN outbox o ON o.channel=s.channel AND o.id='ack:'||s.message
    WHERE s.channel=$channel AND o.receipt IS NOT NULL AND o.state IN ('delivered','read')`;
  if (quotedReceipt) {
    const outbound = db.prepare("SELECT rowid FROM outbox WHERE channel=? AND receipt=? ORDER BY rowid DESC LIMIT 1")
      .get(channel,quotedReceipt);
    if (outbound) return db.prepare(`${sighting} AND o.rowid=$row`).get({channel,row:outbound.rowid}) ?? null;
    if (!hasHostedArrivals(db)) return null;
    return db.prepare(`${sighting} AND s.message=(SELECT 'linq:'||id FROM hosted_inbound WHERE id=$receipt)`)
      .get({channel,receipt:quotedReceipt}) ?? null;
  }
  if (!hasHostedDeliveryHistory(db)) return null;
  // Use owner arrival order as well as the inbox. Some hosted controls leave
  // no inbox row, while an older request can finish after this one arrives.
  const sent = Number.isFinite(messageTime) ? Math.min(messageTime,now) : now;
  return db.prepare(`${sighting}
    AND $carrier=(SELECT id FROM hosted_inbound ORDER BY rowid DESC LIMIT 1)
    AND s.message=(${precedingOwnerMessage})
    AND s.message=(SELECT id FROM inbox WHERE channel=$channel ORDER BY rowid DESC LIMIT 1)
    AND (SELECT delivered FROM phone_delivery_times WHERE id=o.id)<=$sent
    AND o.id=(${latestVisibleDelivery})`)
    .get({channel,carrier:id.slice(5),since:now-recentSighting,now,sent}) ?? null;
}

export function instagramDeliveredSlidesSighting(db, {id, channel, quotedReceipt, messageTime, now = Date.now()}, {individual = false, carousel = false, motion = false} = {}) {
  if (channel !== "imessage" || !id.startsWith("linq:")) return null;
  const member = (extra = "") => `SELECT m.draft AS id,m.version,m.request,m.position,r.task AS source${extra} FROM instagram_slide_deliveries m
    JOIN result_requests r ON r.id=m.request AND r.channel=$channel AND r.state='done'
    JOIN result_request_scopes s ON s.request=m.request AND s.kind='saved-draft-slides'
    JOIN outbox o ON o.channel=r.channel AND (o.id=m.outbox OR (m.position IS NOT NULL AND o.id='download:'||m.outbox))
    WHERE o.receipt IS NOT NULL AND o.state IN ('delivered','read')`;
  if (quotedReceipt) {
    const row = db.prepare(`${member()} AND o.rowid=(SELECT rowid FROM outbox WHERE channel=$channel AND receipt=$receipt
      ORDER BY rowid DESC LIMIT 1)`).get({channel,receipt:quotedReceipt});
    if (!row || (individual ? row.position === null : row.position !== null && !carousel)) return null;
    return {...row,position:individual ? row.position : null,ready:true};
  }
  if (individual || !Number.isFinite(messageTime) || messageTime > now+5000 || !hasHostedDeliveryHistory(db)) return null;
  const sent = Math.min(messageTime,now);
  const carrier = id.slice(5), since = now-recentSighting;
  let row = db.prepare(`${member()}
    AND $carrier=(SELECT id FROM hosted_inbound ORDER BY rowid DESC LIMIT 1)
    AND m.request=(${precedingOwnerMessage})
    AND m.request=(SELECT id FROM inbox WHERE channel=$channel ORDER BY rowid DESC LIMIT 1)
    AND (SELECT delivered FROM phone_delivery_times WHERE id=o.id)<=$sent
    AND o.id=(${latestVisibleDelivery})`)
    .get({channel,carrier,since,now,sent});
  if (!row && motion) {
    // The owner can refer to the carousel they just asked for even if a background reply arrived after it.
    const recent = db.prepare(`${member(`,o.rowid AS deliveryOrder,
      (SELECT delivered FROM phone_delivery_times WHERE id=o.id) AS deliveredAt,
      (${precedingOwnerMessage}) AS lastOwner,
      (SELECT id FROM inbox WHERE channel=$channel ORDER BY rowid DESC LIMIT 1) AS lastInbox`)}
      AND $carrier=(SELECT id FROM hosted_inbound ORDER BY rowid DESC LIMIT 1)
      AND EXISTS(SELECT 1 FROM hosted_inbound owner WHERE 'linq:'||owner.id=m.request AND owner.id<>$carrier)
      AND deliveredAt BETWEEN $since AND $now
      ORDER BY (SELECT rowid FROM hosted_inbound owner WHERE 'linq:'||owner.id=m.request) DESC,
        deliveredAt DESC,o.rowid DESC LIMIT 1`).get({channel,carrier,since,now});
    if (recent) {
      const {deliveryOrder,deliveredAt,lastOwner,lastInbox,...batch} = recent;
      const competing = db.prepare(`SELECT 1 FROM outbox o JOIN phone_delivery_times d ON d.id=o.id
        LEFT JOIN result_delivery result ON result.id=CASE WHEN o.id GLOB 'download:*' THEN substr(o.id,10) ELSE o.id END
        LEFT JOIN result_files file ON file.id=result.file
        WHERE o.channel=? AND o.state IN ('delivered','read') AND d.delivered<=?
        AND (d.delivered>? OR (d.delivered=? AND o.rowid>?))
        AND (file.mime LIKE 'image/%' OR file.mime LIKE 'video/%' OR o.id GLOB 'caption:*')
        LIMIT 1`).get(channel,sent,deliveredAt,deliveredAt,deliveryOrder);
      if (batch.request !== lastOwner || batch.request !== lastInbox || deliveredAt > sent || competing)
        return {...batch,position:null,ready:false,ambiguous:true};
      row = batch;
    }
  }
  if (!row) return null;
  const missing = db.prepare(`SELECT 1 FROM instagram_slide_deliveries m WHERE m.request=? AND m.position IS NOT NULL
    AND NOT EXISTS(SELECT 1 FROM outbox o JOIN phone_delivery_times time ON time.id=o.id
      WHERE o.id IN (m.outbox,'download:'||m.outbox) AND o.channel=? AND o.receipt IS NOT NULL
      AND o.state IN ('delivered','read') AND time.delivered<=?) LIMIT 1`).get(row.request,channel,sent);
  return {...row,position:null,ready:!missing};
}

export function historicalInstagramScreenshotSource(db, {id, channel, quotedReceipt, messageTime, lookupContinuation, now = Date.now()}, {withBytes = false} = {}) {
  if (channel !== "imessage" || !id.startsWith("linq:") || !hasHostedArrivals(db)) return null;
  const source = `SELECT owner.id${withBytes ? ",file.bytes" : ""} FROM inbox owner
    JOIN hosted_inbound arrival ON owner.id='linq:'||arrival.id
    JOIN tasks t ON t.request=arrival.request AND t.channel=owner.channel AND t.state='success'
    JOIN incoming_files file ON file.task=t.id AND file.id=owner.id AND file.command IS NULL
    JOIN outbox o ON o.id='result:'||t.id AND o.channel=owner.channel AND o.state IN ('delivered','read')
    WHERE owner.channel=$channel AND arrival.id!=$carrier AND trim(owner.text)='' AND t.media IS NULL
    AND o.receipt IS NOT NULL AND length(file.bytes) BETWEEN 1 AND $mediaLimit
    AND lower(file.mime) IN ('image/jpeg','image/png','image/webp','image/heic','image/heif')
    AND NOT EXISTS (SELECT 1 FROM incoming_files other WHERE other.id!=file.id
      AND (other.task=t.id OR instr(other.id,owner.id||':')=1))
    AND NOT EXISTS (SELECT 1 FROM instagram_screenshot_sightings s WHERE s.message=owner.id)`;
  const params = {channel,carrier:id.slice(5)};
  const read = (query, bindings) => {
    const row = db.prepare(source+query).get({...params,...bindings,mediaLimit});
    if (!row) return null;
    return withBytes ? {id:row.id,bytes:Buffer.from(row.bytes)} : {id:row.id};
  };
  const readFromAnchor = (query, bindings, lookupOnly = false) => {
    const direct = !lookupOnly && read(query,bindings);
    if (direct) return direct;
    const anchor = db.prepare(`SELECT t.id,run.work,t.session,owner.text FROM inbox owner
      JOIN hosted_inbound arrival ON owner.id='linq:'||arrival.id
      JOIN tasks t ON t.request=arrival.request AND t.channel=owner.channel AND t.state='success'
      JOIN personal_work_runs run ON run.task=t.id AND run.work<t.id
      JOIN personal_work_runs original ON original.task=run.work AND original.work=run.work
      JOIN outbox o ON o.id='result:'||t.id AND o.channel=owner.channel AND o.state IN ('delivered','read')
      WHERE owner.channel=$channel AND arrival.id!=$carrier AND t.session IS NOT NULL AND o.receipt IS NOT NULL${query}`)
      .get({...params,...bindings});
    if (!anchor || (lookupOnly && instagramScreenshotIntent(anchor.text) !== "lookup")) return null;
    // A descriptive reply may have opened a task on the screenshot's work in
    // older releases. Only follow that work through owner lookup messages.
    const trail = db.prepare(`SELECT owner.text,t.channel,t.state,t.session,t.media,
      EXISTS (SELECT 1 FROM incoming_files f WHERE f.task=t.id OR f.id=owner.id OR instr(f.id,owner.id||':')=1)
        OR EXISTS (SELECT 1 FROM personal_revision_sources source WHERE source.task=t.id)
        OR EXISTS (SELECT 1 FROM result_files f WHERE f.task=t.id) AS hasMedia
      FROM personal_work_runs run JOIN tasks t ON t.id=run.task
      LEFT JOIN hosted_inbound arrival ON arrival.request=t.request
      LEFT JOIN inbox owner ON owner.id='linq:'||arrival.id AND owner.channel=t.channel
      WHERE run.work=? AND run.task>? AND run.task<=?`)
      .all(anchor.work,anchor.work,anchor.id);
    if (trail.some(turn=>turn.channel !== channel || turn.state !== "success" || turn.session !== anchor.session ||
        turn.media !== null || turn.hasMedia || !turn.text?.trim() ||
        !["lookup","reference"].includes(instagramScreenshotIntent(turn.text)))) return null;
    return read(" AND t.id=$task AND t.session=$session",{task:anchor.work,session:anchor.session});
  };
  if (quotedReceipt) {
    const outbound = db.prepare("SELECT id,state FROM outbox WHERE channel=? AND receipt=? ORDER BY rowid DESC LIMIT 1")
      .get(channel,quotedReceipt);
    if (!outbound) return readFromAnchor(" AND arrival.id=$receipt",{receipt:quotedReceipt});
    const result = /^result:([1-9]\d*)(?::\d+)?$/.exec(outbound.id);
    if (!result || !["delivered","read"].includes(outbound.state)) return null;
    return readFromAnchor(" AND t.id=$task",{task:result[1]});
  }
  if (!Number.isFinite(messageTime) || messageTime > now+5000 || !hasHostedDeliveryHistory(db)) return null;
  const adjacent = `
    AND $carrier=(SELECT id FROM hosted_inbound ORDER BY rowid DESC LIMIT 1)
    AND owner.id=(${precedingOwnerMessage})
    AND owner.id=(SELECT id FROM inbox WHERE channel=$channel ORDER BY rowid DESC LIMIT 1)
    AND (SELECT delivered FROM phone_delivery_times WHERE id=o.id)<=$sent
    AND o.id=(${latestVisibleDelivery})`;
  const sent = Math.min(messageTime,now);
  const recent = readFromAnchor(adjacent,{since:now-recentSighting,now,sent});
  if (recent || !lookupContinuation) return recent;
  // An explicit retry can continue a delivered lookup that still owns the exchange.
  // The initial image and any non-lookup replies still use the normal recency window.
  return readFromAnchor(adjacent,{since:0,now,sent},true);
}

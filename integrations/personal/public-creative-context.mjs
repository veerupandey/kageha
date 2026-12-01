import { publicCreativeReadSource, publicCreativeRevision, publicCreativeSourceBoundary, publicCreativeSources } from "./public-creative.mjs";
import { delegatedResearchFollowup } from "./topic-routing.mjs";

export function publicCreativeTaskSources(db, task, deskOrigin) {
  if (task?.channel !== "imessage" || !deskOrigin || !/^personal-[a-f0-9]{32}$/.test(task.request)) return [];
  const desk = URL.parse(deskOrigin);
  if (!desk) return [];
  const research = delegatedResearchFollowup(task.text);
  const socialDraft = !!research?.draftStyle;
  const publicHost = source => source && new URL(source).hostname !== desk.hostname;
  if (socialDraft && research.source) return [publicCreativeReadSource(research.source)].filter(publicHost);
  const publicSources = text => publicCreativeSources(text,{allowProductSource:socialDraft}).filter(publicHost);
  const direct = publicSources(task.text);
  if (direct.length || !task.session || !socialDraft && !publicCreativeRevision(task.text)) return direct;
  if (db.prepare(`SELECT count(*) AS n FROM sqlite_schema WHERE type='table'
    AND name IN ('hosted_inbound','hosted_receipts')`).get().n !== 2) return [];

  const history = db.prepare(`SELECT owner.text,receipt.receipt IS NOT NULL AS delivered FROM personal_work_runs current
    JOIN personal_work_runs previous ON previous.work=current.work AND previous.revision<=current.revision AND previous.task<current.task
    JOIN tasks earlier ON earlier.id=previous.task AND earlier.channel=? AND earlier.session=?
    JOIN hosted_inbound arrival ON arrival.request=earlier.request
    JOIN inbox owner ON owner.id='linq:'||arrival.id AND owner.channel=earlier.channel
    LEFT JOIN outbox result ON result.id='result:'||earlier.id AND result.channel=earlier.channel
      AND result.state IN ('delivered','read') AND earlier.state IN ('success','unverified')
    LEFT JOIN hosted_receipts receipt ON receipt.receipt=result.receipt AND receipt.state='delivered'
    WHERE current.task=? ORDER BY earlier.id DESC`).all(task.channel,task.session,task.id);
  for (const prior of history) {
    if (!publicCreativeSourceBoundary(prior.text)) continue;
    // A newer owner's source direction takes precedence even if it didn't yield a usable brief.
    return prior.delivered ? publicSources(prior.text) : [];
  }
  return [];
}

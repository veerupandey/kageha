// Only versioned fixtures enter the separate maintenance profile. Chat text,
// recipient IDs, live workspace contents and provider errors stay in the pilot.
const fixtures = {
  topic_admission_conflict: {
    title:"Recover a stalled Personal topic",
    steps:"Replay a Personal follow-up whose session admits no new turn because the backend still has an active turn. Use synthetic session, task and receipt IDs. Reproduce the bounded fallback, make sure a pending clarification can still be answered, and verify an unrelated topic can run. Run the relevant Personal tests.",
  },
  missing_turn_receipt: {
    title:"Handle a missing backend turn receipt",
    steps:"Replay an accepted Personal task whose backend response omits turn_id. Use empty synthetic requests and identifiers. Confirm the gateway resolves the original receipt before retrying and avoids creating a second turn. Run the relevant Personal tests.",
  },
};

export function harnessRepair(db, cfg, api) {
  if (!cfg || !api) return null;
  if (!/^[a-f0-9]{40,64}$/i.test(cfg.build || "") || !/^[\w.-]{1,128}$/.test(cfg.session || ""))
    throw Error("Harness repairs require a pinned build and dedicated review session");
  db.exec(`CREATE TABLE IF NOT EXISTS personal_harness_repairs(
    build TEXT NOT NULL, defect TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'queued',
    job TEXT, attempts INTEGER NOT NULL DEFAULT 0, next INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(build,defect))`);
  let busy = false;
  return {
    report(defect) {
      if (Object.hasOwn(fixtures,defect))
        db.prepare("INSERT OR IGNORE INTO personal_harness_repairs(build,defect) VALUES(?,?)").run(cfg.build,defect);
    },
    async tick() {
      if (busy) return;
      const row = db.prepare(`SELECT * FROM personal_harness_repairs
        WHERE state='queued' AND next<=? ORDER BY rowid LIMIT 1`).get(Date.now());
      if (!row) return;
      const fixture = fixtures[row.defect];
      busy = true;
      try {
        const job = await api("/api/jobs",{
          session_id:cfg.session,
          agent_id:cfg.agent || "main",
          client_request_id:"repair-"+row.defect+"-"+row.build,
          title:fixture.title,
          objective:fixture.steps + " Keep all changes in this review worktree. Record the failing and passing tests in the result for maintainer review.",
          isolation:"worktree",review_patch:true,keep_worktree:true,base_ref:row.build,
        });
        if (typeof job.id !== "string" || !job.id) throw Error("Repair worker did not return a receipt");
        db.prepare("UPDATE personal_harness_repairs SET state='submitted',job=? WHERE build=? AND defect=?")
          .run(job.id,row.build,row.defect);
      } catch (error) {
        const stopped = row.attempts >= 2 || (error.status >= 400 && error.status < 500 && error.status !== 429);
        db.prepare("UPDATE personal_harness_repairs SET attempts=attempts+1,next=?,state=? WHERE build=? AND defect=?")
          .run(Date.now()+20_000,stopped ? "failed" : "queued",row.build,row.defect);
      } finally {
        busy = false;
      }
    },
  };
}

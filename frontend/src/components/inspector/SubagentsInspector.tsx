import { useMemo, useRef, useState } from "react";
import { ArrowUpRight, Check, ChevronDown, ChevronRight, GitBranch, X } from "lucide-react";
import { api, makeClientRequestId } from "../../lib/api";
import type { WorkerJob } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { Markdown } from "../chat/Markdown";

type WorkerNode = { worker: WorkerJob; children: WorkerNode[] };
const emptyWorkers: WorkerJob[] = [];

// parent_chat references the parent's child_chat. Broken links remain visible;
// cyclic links are cut before rendering so malformed snapshots cannot recurse.
function workerTree(workers: WorkerJob[], sessionId: string | null): WorkerNode[] {
  const nodes = workers.map((worker) => ({ worker, children: [] as WorkerNode[] }));
  const byChat = new Map<string, WorkerNode>();
  for (const node of nodes) {
    if (node.worker.child_chat) byChat.set(node.worker.child_chat, node);
  }
  const byJob = new Map(nodes.map((node) => [node.worker.id, node]));
  const parents = new Map<WorkerNode, WorkerNode>();
  const roots: WorkerNode[] = [];
  for (const node of nodes) {
    if (sessionId && node.worker.parent_chat === sessionId) {
      roots.push(node);
      continue;
    }
    const parent = byJob.get(node.worker.parent_job_id ?? "") ?? byChat.get(node.worker.parent_chat ?? "");
    const visited = new Set<WorkerNode>([node]);
    let cursor = parent;
    while (cursor && !visited.has(cursor)) {
      visited.add(cursor);
      cursor = parents.get(cursor);
    }
    if (!parent || cursor) roots.push(node);
    else {
      parents.set(node, parent);
      parent.children.push(node);
    }
  }
  return roots;
}

function statusStyle(status: string) {
  if (/^(running|working|streaming|active|started)$/.test(status)) return "bg-[var(--accent-soft)] text-[var(--accent)]";
  if (/^(completed|complete|done|success|succeeded)$/.test(status)) return "bg-[var(--success-soft)] text-[var(--success)]";
  if (/^(failed|error|denied|cancelled|canceled)$/.test(status)) return "bg-[var(--danger-soft)] text-[var(--danger)]";
  if (/approval|waiting|blocked|pending/.test(status)) return "bg-[var(--warning-soft)] text-[var(--warning)]";
  return "bg-[var(--surface-active)] text-[var(--text-secondary)]";
}

export function SubagentsInspector() {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const workers = useAppStore((s) => s.activeSessionId ? s.runsById[s.activeSessionId]?.workers ?? emptyWorkers : emptyWorkers);
  const tree = useMemo(() => workerTree(workers, sessionId), [workers, sessionId]);
  const active = workers.filter((worker) => /running|working|streaming|active|started/.test(worker.status ?? worker.state ?? "")).length;

  return <section aria-label="Session subagents" className="h-full overflow-auto">
    <div className="flex items-center justify-between border-b px-4 py-3">
      <h2 className="text-xs font-medium text-[var(--text-secondary)]">Worker activity</h2>
      <span role="status" className="text-xs text-[var(--text-muted)]">{workers.length ? `${active} active / ${workers.length} total` : "No workers"}</span>
    </div>
    {tree.length ? <ul className="space-y-3 p-4">{tree.map((node) => <WorkerBranch key={node.worker.id} node={node} />)}</ul> : <div className="px-6 py-14 text-center">
      <GitBranch size={28} strokeWidth={1.25} className="mx-auto mb-4 text-[var(--text-muted)]" />
      <p className="text-sm text-[var(--text-secondary)]">{sessionId ? "Delegated work appears here." : "Open a session to view its subagents."}</p>
      <p className="mt-2 text-xs leading-relaxed text-[var(--text-muted)]">Follow each worker’s progress and open its conversation for details.</p>
    </div>}
  </section>;
}

function WorkerBranch({ node }: { node: WorkerNode }) {
  const { worker, children } = node;
  const [expanded, setExpanded] = useState(true);
  const [busy, setBusy] = useState(false);
  const [confirmResume, setConfirmResume] = useState(false);
  const [steering, setSteering] = useState("");
  const resumeRequest = useRef<{ revision?: number; id: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const decideApproval = useAppStore((s) => s.decideApproval);
  const openSession = useAppStore((s) => s.openSession);
  const approval = worker.pending_approval;
  const pending = Boolean(approval);
  const status = pending ? "waiting approval" : worker.status ?? worker.state ?? "pending";
  const title = worker.title || worker.name || worker.agent_id || "Worker";
  const objective = worker.objective || worker.task;
  const actionClass = "inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-[13px] disabled:opacity-40 focus-visible:outline-2 focus-visible:outline-[var(--accent)]";

  async function decide(approved: boolean) {
    if (!approval) return;
    setBusy(true);
    setError(null);
    try {
      await decideApproval(approval.approval_id, approved);

    } catch (reason) { setError(reason instanceof Error ? reason.message : "Approval could not be saved. Try again."); }
    finally { setBusy(false); }
  }

  async function open() {
    if (!worker.child_chat) return;
    setBusy(true);
    setError(null);
    try { await openSession(worker.child_chat); }
    catch (reason) { setError(reason instanceof Error ? reason.message : "Could not open worker conversation."); }
    finally { setBusy(false); }
  }

  const activity = worker.activity;
  const payload = activity?.payload as Record<string, unknown> | undefined;
  const currentToolLabel = worker.progress?.current_tool?.label;
  const activityLabel = currentToolLabel ?? activity?.label ?? payload?.label ?? payload?.message ?? worker.progress?.label;
  const stepCount = typeof worker.progress?.steps === "number" && worker.progress.steps > 0 ? worker.progress.steps : null;
  const elapsedSec = typeof worker.progress?.elapsed_s === "number" && worker.progress.elapsed_s >= 1
    ? Math.round(worker.progress.elapsed_s)
    : null;
  const elapsedLabel = elapsedSec !== null
    ? (elapsedSec < 60 ? `${elapsedSec}s` : `${Math.floor(elapsedSec / 60)}m ${elapsedSec % 60}s`)
    : null;
  const live = /queued|running|working|streaming|active|started|waiting/.test(status);
  const canSteer = worker.controls?.steer ?? live;
  const canCancel = worker.controls?.cancel ?? live;

  async function control(action: "message" | "cancel" | "resume") {
    const message = steering.trim();
    if (action === "message" && !message) return;
    if (action === "resume" && (!resumeRequest.current || resumeRequest.current.revision !== worker.revision)) {
      resumeRequest.current = { revision: worker.revision, id: makeClientRequestId() };
    }
    setBusy(true);
    setError(null);
    try {
      await api.controlWorker(worker.id, action, {
        expected_revision: worker.revision,
        expected_turn_id: worker.progress?.turn_id,
        ...(action === "message" ? { message } : {}),
        ...(action === "resume" ? { confirmed: true, client_request_id: resumeRequest.current?.id } : {}),
      });
      if (action === "message") setSteering("");
      if (action === "resume") {
        resumeRequest.current = null;
        setConfirmResume(false);
      }
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "Could not update worker.");
    } finally {
      setBusy(false);
    }
  }

  const displayModel = worker.model ? worker.model.split("/").pop() || worker.model : null;
  const formattedStatus = status
    .replaceAll("_", " ")
    .replace(/^\w/, (ch) => ch.toUpperCase());

  return <li className="min-w-0">
    <article className="rounded-xl border bg-[var(--bg)] p-3">
      <div className="flex items-start gap-2">
        {children.length > 0 && <button aria-label={`${expanded ? "Collapse" : "Expand"} ${title}`} aria-expanded={expanded} onClick={() => setExpanded(!expanded)} className="mt-0.5 rounded text-[var(--text-muted)] focus-visible:outline-2 focus-visible:outline-[var(--accent)]">{expanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</button>}
        <div className="min-w-0 flex-1">
          <button disabled={!worker.child_chat || busy} onClick={() => void open()} title={worker.child_chat ? "Open worker conversation" : "No conversation available"} className="flex max-w-full items-center gap-1.5 rounded text-left text-[13px] font-medium hover:text-[var(--accent)] focus-visible:outline-2 focus-visible:outline-[var(--accent)] disabled:text-[var(--text-secondary)]">
            <span className="truncate">{title}</span>{worker.child_chat && <ArrowUpRight size={13} className="shrink-0" />}
          </button>
          {displayModel && <p className="mt-1 truncate text-xs text-[var(--text-muted)]" title={worker.model}>{displayModel}</p>}
        </div>
        <span className={`shrink-0 rounded px-1.5 py-0.5 text-xs font-medium ${statusStyle(status.toLowerCase())}`}>{formattedStatus}</span>
      </div>
      {objective && <p title={objective} className="mt-2 line-clamp-2 whitespace-pre-wrap break-words text-xs leading-relaxed text-[var(--text-secondary)]">{objective}</p>}
      {worker.task && worker.objective && worker.task !== worker.objective && <p title={worker.task} className="mt-1.5 line-clamp-2 whitespace-pre-wrap break-words text-xs text-[var(--text-muted)]">{worker.task}</p>}
      {worker.result?.error && <p className="mt-2 whitespace-pre-wrap break-words text-xs text-[var(--danger)]">{worker.result.error}</p>}
      {worker.result?.message && <details className="mt-2 text-xs text-[var(--text-secondary)]">
        <summary className="cursor-pointer text-[var(--text-muted)]">Result</summary>
        <div className="mt-2"><Markdown text={worker.result.message} /></div>
      </details>}
      {(live || typeof activityLabel === "string" || stepCount || elapsedLabel) && (
        <div className="mt-2 flex items-center gap-2 text-xs text-[var(--text-muted)]">
          {live && <span className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-[var(--accent)]" />}
          <span className="truncate">
            {typeof activityLabel === "string" && activityLabel && activityLabel !== status
              ? activityLabel
              : live ? "Working…" : null}
          </span>
          <span className="ml-auto shrink-0 tabular-nums">
            {[stepCount ? `${stepCount} ${stepCount === 1 ? "action" : "actions"}` : null, elapsedLabel].filter(Boolean).join(" · ")}
          </span>
        </div>
      )}
      {approval && <div className="mt-3 border-t pt-3">
        <p className="mb-2 whitespace-pre-wrap break-words text-xs leading-relaxed text-[var(--warning)]">{approval.detail || "This worker needs approval to continue."}</p>
        {approval.action === "ask_human" ? (
          <button type="button" disabled={busy || !worker.child_chat} className={actionClass} onClick={() => void open()}>Open question</button>
        ) : <div className="flex gap-2">
          <button disabled={busy} onClick={() => void decide(true)} className={`${actionClass} bg-[var(--success-soft)] text-[var(--success)]`}><Check size={13} />Approve</button>
          <button disabled={busy} onClick={() => void decide(false)} className={`${actionClass} bg-[var(--danger-soft)] text-[var(--danger)]`}><X size={13} />Deny</button>
        </div>}
      </div>}
      {(canSteer || canCancel || worker.controls?.resume) && <div className="mt-2.5 flex flex-wrap items-center gap-1.5 border-t pt-2.5">
        {canSteer && <form className="flex min-w-0 flex-1 gap-1.5" onSubmit={(event) => { event.preventDefault(); void control("message"); }}>
          <input value={steering} onChange={(event) => setSteering(event.target.value)} aria-label={`Message for ${title}`}
            className="min-w-0 flex-1 rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2 py-1 text-xs outline-none focus:border-[var(--accent)]" placeholder="Message worker" />
          <button className={`${actionClass} border border-[var(--border-strong)] bg-[var(--surface)] hover:bg-[var(--surface-hover)]`} disabled={busy || !steering.trim()}>Steer</button>
        </form>}
        {canCancel && <button type="button" className={`${actionClass} border border-[var(--border-strong)] bg-[var(--surface)] text-[var(--danger)] hover:bg-[var(--danger-soft)]`} disabled={busy} onClick={() => void control("cancel")}>Cancel</button>}
        {worker.controls?.resume && (
          confirmResume ? (
            <div className="flex items-center gap-1.5">
              <button type="button" className={`${actionClass} border border-[var(--accent-ring)] bg-[var(--accent-soft)] text-[var(--accent)]`} disabled={busy} onClick={() => void control("resume")}>Confirm resume</button>
              <button type="button" className="rounded px-2 py-1 text-xs text-[var(--text-muted)] hover:text-[var(--text)]" disabled={busy} onClick={() => setConfirmResume(false)}>Cancel</button>
            </div>
          ) : (
            <button type="button" className={`${actionClass} border border-[var(--border-strong)] bg-[var(--surface)] hover:bg-[var(--surface-hover)]`} disabled={busy} onClick={() => setConfirmResume(true)}>Resume</button>
          )
        )}
      </div>}
      {error && <p role="alert" className="mt-3 text-xs text-[var(--danger)]">{error}</p>}
    </article>
    {expanded && children.length > 0 && <ul className="mt-3 ml-3 space-y-3 border-l pl-3">{children.map((child) => <WorkerBranch key={child.worker.id} node={child} />)}</ul>}
  </li>;
}

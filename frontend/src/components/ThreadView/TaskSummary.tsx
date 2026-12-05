import { useRef, useState } from "react";
import type { ChatMessage, RunStatus } from "../../api/types";
import { friendlyActivityLabel, friendlyPlanStepText } from "../../lib/activityUi";
import { deliveredPaths } from "../../lib/deliverables";
import { Icon } from "../../lib/icons";
import { renderMarkdownHtml } from "../../lib/markdownHtml";
import { collectMessageToolCards } from "../../lib/messageArtifacts";
import { isDeliveryUnconfirmed } from "../../lib/runStatus";
import type { TruthSnapshot } from "../../lib/sessionTruth";
import { focusTaskElement, focusTaskRequest, savedTaskResponseHtml } from "../../lib/taskFocus";
import { toolChipKind, toolChipSummary } from "../../lib/transcript";
import { useTaskReview } from "../../lib/useTaskReview";
import { plainSpeakable } from "../../lib/voiceClient";
import { inboxDeliveryLabel, inboxFileLink } from "../../lib/workInbox";
import { delegatedWorkers, workerHandoffNeedsReview, WORKER_TERMINAL, workerName, workerStatus } from "../../lib/workerPresentation";
import { useAppStore } from "../../store";
import { approvalStatusLabel, isApprovalSuppressed, isCredentialApproval, isQuestionApproval } from "../../store/helpers";
import { useDurableJobs } from "../DurableJobs";
import { ToolDetails } from "../Transcript/ToolDetails";
import { TaskHandoff } from "./TaskHandoff";

function latestTurnResponse(messages: ChatMessage[]) {
  const lastRequest = messages.findLastIndex(message => message.role === "user" && !message.steering);
  return messages.findLast((message, index) => index > lastRequest &&
    message.role === "assistant" && !message.id.startsWith("job:"));
}

const statusPresentation: Record<RunStatus, { title: string; tone: string; icon: typeof Icon.Check }> = {
  idle: { title: "Latest response", tone: "neutral", icon: Icon.Message },
  running: { title: "Working", tone: "active", icon: Icon.Activity },
  success: { title: "Result ready", tone: "ready", icon: Icon.Check },
  error: { title: "Task failed", tone: "error", icon: Icon.Alert },
  cancelled: { title: "Task stopped", tone: "neutral", icon: Icon.Close },
  interrupted: { title: "Task interrupted", tone: "attention", icon: Icon.Alert },
  waiting_approval: { title: "Needs your input", tone: "attention", icon: Icon.Message },
};

const activeTool = (status?: string) => ["running", "pending", "requested"].includes(status || "");
const summaryPreview = (text: string) => plainSpeakable(text.trim().split(/\n\s*\n/, 1)[0]);
const specialistWait = (tool?: string) => /^(agent_wait|agent_wait_all|agent_wait_any)$/.test(tool || "");


export function TaskSummary({ onOpenFile, onOpenBrowser, inboxDelivery, truth, resultTurn, specialistsExpanded, onToggleSpecialists }: {
  onOpenFile: (path: string) => void;
  onOpenBrowser?: (handoffId: string) => void;
  inboxDelivery?: { turn: string; label: string };
  truth?: TruthSnapshot;
  resultTurn?: string;
  specialistsExpanded?: boolean;
  onToggleSpecialists?: () => void;
}) {
  const sessionId = useAppStore(s => s.sessionId);
  const messages = useAppStore(s => s.messages);
  const runStatus = useAppStore(s => s.runStatus);
  const statusLabel = useAppStore(s => s.statusLabel);
  const pendingApproval = useAppStore(s => s.pendingApproval);
  const todoBoard = useAppStore(s => s.todoBoard);
  const canvasItems = useAppStore(s => s.canvasItems);
  const error = useAppStore(s => s.error);
  const online = useAppStore(s => s.connectionOnline);
  const sending = useAppStore(s => s.sending);
  const transportTurn = useAppStore(s => s.sessionId ? s.runs?.[s.sessionId]?.transport?.turnId : undefined);
  const resuming = useAppStore(s => s.resumingSessionId === sessionId);
  const resume = useAppStore(s => s.resumeLastTask);
  const setRevisionDraft = useAppStore(s => s.setRevisionDraft);
  const showToast = useAppStore(s => s.showToast);
  const openSettings = useAppStore(s => s.openSettings);
  const recoverLiveProgress = useAppStore(s => s.recoverLiveProgress);
  const { jobs } = useDurableJobs(sessionId);
  const [openReview, setOpenReview] = useState("");
  const [confirmResume, setConfirmResume] = useState("");
  const reviewPanel = useRef<HTMLDivElement>(null);

  const live = truth?.data?.session_id === sessionId ? truth?.data?.turn : null;
  const tail = latestTurnResponse(messages);
  const attachedTurn = sending ? transportTurn || (tail?.streaming ? tail.turnId : undefined) : undefined;
  const preparing = Boolean(sending && !attachedTurn && (!tail || tail.streaming));
  const latest = attachedTurn || tail?.turnId || (preparing ? undefined : live?.id);
  const turn = resultTurn || latest;
  const historical = Boolean(resultTurn && (resultTurn !== latest || preparing));
  const matching = live && live.id === turn ? live : null;
  const current = truth?.status === "current" && !historical && !preparing ? matching : null;
  const pending = !historical && pendingApproval?.approval_id &&
    (!pendingApproval.turn_id || !turn || pendingApproval.turn_id === turn) &&
    !isApprovalSuppressed(sessionId || "", pendingApproval) ? pendingApproval : null;
  const response = resultTurn
    ? messages.findLast(message => message.role === "assistant" && !message.id.startsWith("job:") &&
        !message.streaming && message.turnId === resultTurn)
    : attachedTurn && tail?.turnId !== attachedTurn
      ? messages.findLast(message => message.role === "assistant" && message.turnId === attachedTurn && !message.id.startsWith("job:"))
      : tail;
  const status: RunStatus = pending ? "waiting_approval" : historical ? "success"
    : (current?.phase === "waiting_for_unlock" || current?.recovering) ? "running"
    : !sending && current?.resume ? (current.status === "cancelled" ? "cancelled"
      : current.status === "interrupted" ? "interrupted" : "error") : runStatus;
  const running = status === "running";
  const stopped = status === "interrupted" || status === "error" || status === "cancelled";
  const reviewTurn = historical || (!running && !pending) ? turn : undefined;
  const review = useTaskReview(sessionId, reviewTurn, matching?.scheduled_email?.state);
  const saved = review.result;
  const responseText = saved?.response || (!response?.streaming ? response?.text : "");
  const hasResponse = Boolean(responseText?.trim());
  const hasFiles = Boolean(saved?.files.length);
  const delivery = saved?.scheduled_email ?? matching?.scheduled_email;
  const recorded = saved?.personal_delivery || response?.personalDelivery;
  const deliveryLabel = inboxDeliveryLabel("email", delivery?.state) ||
    (inboxDelivery && inboxDelivery.turn === turn ? inboxDelivery.label : null) ||
    inboxDeliveryLabel(recorded?.channel, recorded?.state);
  const unknownDelivery = delivery?.state === "uncertain" || recorded?.state === "uncertain" ||
    Boolean(deliveryLabel?.endsWith("Delivery unknown")) || isDeliveryUnconfirmed(response?.resultStatus, response?.statusLabel);
  const recordedAction = saved?.unconfirmed_action;
  const unknownAction = Boolean(recordedAction || matching?.action_unconfirmed || matching?.failure?.code === "tool_outcome_unverified");
  const incomplete = unknownAction || stopped || saved?.status === "unverified";
  const specialists = delegatedWorkers(jobs, sessionId);
  const activeSpecialists = specialists.filter(job => !WORKER_TERMINAL.has(job.state));
  const waitingSpecialist = activeSpecialists.find(job => job.state === "waiting_input");
  const reviewSpecialist = specialists.find(job => job.state === "failed" || job.state === "interrupted" || workerHandoffNeedsReview(job));
  const specialist = waitingSpecialist || activeSpecialists[0] || reviewSpecialist;
  if (!sessionId || (status === "idle" && !hasResponse && !hasFiles && !specialists.length && !resultTurn)) return null;

  const { title: defaultTitle, tone, icon: StatusIcon } = statusPresentation[status];
  const partialResult = status === "success" && !historical && statusLabel.startsWith("Response finished · ");
  const reconnecting = running && (online === false || /^(Reconnecting|Connection lost)/i.test(statusLabel) ||
    Boolean(matching && truth?.status === "stale"));
  const unlocked = current?.phase === "waiting_for_unlock";
  const recovering = current?.recovering || (running && /^Continuing after restart/i.test(statusLabel));
  const handoff = current?.browser_handoff;
  const progress = running && turn && todoBoard?.turn_id === turn && todoBoard.total > 0 ? todoBoard : null;
  const currentStep = progress?.items.find(item => !item.done &&
    (item.status === "active" || (!item.status && item.id === progress.current_stage_id)));
  const localCard = response && (response.turnId === turn || preparing)
    ? collectMessageToolCards(response).findLast(card => activeTool(card.status)) : undefined;
  const recentActivity = matching?.activity;
  const stepLabel = currentStep ? friendlyPlanStepText(currentStep.text) : "";
  const cardLabel = localCard && (specialistWait(localCard.name) ? "Waiting for specialists" :
    toolChipSummary(localCard) || toolChipKind(localCard.name));
  const activityLabel = recentActivity && (specialistWait(recentActivity.name)
    ? "Waiting for specialists" : toolChipKind(recentActivity.name));
  const recordedActivity = stepLabel || cardLabel || activityLabel || "";
  const openKey = JSON.stringify([sessionId, turn || response?.id || ""]);
  const reviewing = openReview === openKey;
  const canResume = Boolean(turn && stopped && current?.resume?.allowed && !sending && !unknownAction && !unknownDelivery);
  const canRevise = Boolean(turn && saved && (saved.response || saved.files.some(file => inboxFileLink(sessionId, file))) &&
    !["running", "waiting_for_unlock"].includes(saved.status));
  const reviewDetails = Boolean(saved || hasResponse || unknownDelivery || unknownAction || review.loading || review.error);
  let title = defaultTitle;
  let detail = "";
  let activityNote = "";
  if (pending) {
    title = isQuestionApproval(pending) ? "Needs your input"
      : isCredentialApproval(pending) ? "Secure input needed" : approvalStatusLabel(pending);
    detail = isQuestionApproval(pending) ? "Waiting for your answer" : "Waiting for your decision";
  } else if (historical) {
    title = "Saved result";
    detail = responseText ? summaryPreview(responseText)
      : review.loading ? "Opening this result…" : hasFiles ? "Files saved by this task" : "This result is unavailable.";
  } else if (handoff) {
    title = handoff.kind === "session" ? "Browser sign-in needed" : "Browser needs your input";
    detail = handoff.kind === "session" ? "Return to the original browser tab." : "Continue in the original browser tab.";
  } else if (running) {
    if (reconnecting) {
      title = "Reconnecting";
      detail = online === false ? "Waiting for a connection" : /^Reconnecting/i.test(statusLabel) ? statusLabel : "Waiting for live status";
      activityNote = recordedActivity ? `Last recorded activity · ${recordedActivity}` : "";
    } else if (unlocked || recovering) {
      title = unlocked ? "Waiting for credentials" : "Recovering";
      detail = unlocked ? "Unlock saved credentials to continue this turn." : "Restoring the saved checkpoint.";
      activityNote = recordedActivity ? `Last recorded activity · ${recordedActivity}` : "";
    } else {
      const label = friendlyActivityLabel(statusLabel);
      detail = stepLabel || cardLabel || (activeTool(recentActivity?.status) ? activityLabel : "") ||
        (label.replace(/[.…]+$/, "") === title ? "" : label) || "";
      if (recordedActivity && detail !== recordedActivity) activityNote = `Last recorded activity · ${recordedActivity}`;
    }
    if (waitingSpecialist && !activityNote) activityNote = "A specialist is waiting for your input.";
  } else if (stopped) {
    const failure = status === "error" ? error || (responseText ? plainSpeakable(responseText) : "") : "";
    const context = /^(Error|Cancelled)$/.test(statusLabel) ? "" : statusLabel;
    detail = matching?.failure?.cause || response?.failureCause || failure || current?.resume?.reason || context ||
      (status === "cancelled" ? "This turn was stopped." : "The turn ended before a final response was recorded.");
    if (current?.resume?.reason && current.resume.reason !== detail) activityNote = current.resume.reason;
  } else if (partialResult) {
    title = "Response ready for review";
    const notice = statusLabel.replace("Response finished · ", "");
    detail = notice.charAt(0).toUpperCase() + notice.slice(1);
  } else if (hasResponse) {
    detail = summaryPreview(responseText || "");
  } else {
    title = hasFiles ? "Result ready" : status === "success" ? "Task finished" : "Background work";
  }

  const reviewRequest = () => {
    if (!pending || !focusTaskRequest(messages, pending, sessionId)) focusTaskElement(document.getElementById("conversation"));
  };
  const readResponse = () => {
    const article = response && [...document.querySelectorAll<HTMLElement>("[data-thread-message]")]
      .findLast(element => element.dataset.threadMessage === response.id);
    if (!focusTaskElement(article || null, "start")) showReview();
  };
  const showReview = (refresh = false) => {
    setOpenReview(openKey);
    if (refresh) {
      review.refresh();
      if (!historical && isDeliveryUnconfirmed(response?.resultStatus, response?.statusLabel))
        void recoverLiveProgress?.(sessionId);
    }
    requestAnimationFrame(() => focusTaskElement(reviewPanel.current));
  };
  const closeReview = () => {
    setOpenReview("");
    focusTaskElement(document.getElementById("task-review-action"));
  };
  const askToResume = () => {
    setConfirmResume(openKey);
    requestAnimationFrame(() => focusTaskElement(document.getElementById("confirm-task-continuation")));
  };
  const resumeTask = async () => {
    if (!canResume || !turn || resuming) return;
    setConfirmResume("");
    try { await resume(undefined, turn); }
    catch (cause) { showToast(cause instanceof Error ? cause.message : "Could not continue this task."); }
  };
  const requestRevision = () => {
    if (!canRevise || !turn || !saved) return;
    setRevisionDraft(sessionId, { turnId: turn, title: plainSpeakable(saved.objective).trim().replace(/\s+/g, " ").slice(0, 96) || "Saved result" });
    focusTaskElement(document.getElementById("message-input"));
  };
  const legacyPaths = !turn && response && !response.streaming && !stopped && !running
    ? [...new Set([...(response.attachments || []), ...deliveredPaths(response, canvasItems.map(item => item.path))])]
      .filter(path => canvasItems.some(item => item.path === path && item.available !== false)) : [];
  const reviewAction = saved || (resultTurn && reviewDetails);
  const handoffTarget = !turn ? undefined
    : pending && isQuestionApproval(pending) ? { turn, kind: "question" as const, item: pending.approval_id }
    : saved?.status === "completed" && (hasResponse || hasFiles) ? { turn, kind: "result" as const }
    : { turn, kind: "task" as const };

  return (
    <section aria-label="Task summary" className="ka-task-summary"
      data-tone={pending || handoff || partialResult || unknownDelivery ? "attention" : tone}>
      <div className="ka-task-summary-sheet">
        <div className="ka-task-summary-main">
          <span className="ka-task-summary-mark" aria-hidden="true"><StatusIcon size={19} /></span>
          <div className="ka-task-summary-copy">
            <h2 aria-live="polite">{title}</h2>
            {detail && <p className="ka-task-summary-detail">{detail}</p>}
            {activityNote && <p className="ka-task-summary-note">{activityNote}</p>}
            {deliveryLabel && <p className="ka-task-delivery"><Icon.Send size={13} aria-hidden="true" />{deliveryLabel}</p>}
            {progress && <div className="ka-task-summary-progress">
              <progress aria-label="Plan progress" value={progress.done} max={progress.total} />
              <span>{progress.done} of {progress.total} steps</span>
            </div>}
          </div>
          {pending ? (
            <button type="button" className="ka-task-summary-action" onClick={reviewRequest}>
              Review request <Icon.Forward size={14} />
            </button>
          ) : handoff && onOpenBrowser ? (
            <button type="button" className="ka-task-summary-action" onClick={() => onOpenBrowser(handoff.id)}>
              Open browser <Icon.Forward size={14} />
            </button>
          ) : unlocked ? (
            <button type="button" className="ka-task-summary-action" onClick={() => openSettings("models")}>Open model settings</button>
          ) : unknownDelivery ? (
            <button type="button" id="task-review-action" className="ka-task-summary-action" onClick={() => showReview(true)}>Check delivery</button>
          ) : unknownAction ? (
            <button type="button" id="task-review-action" className="ka-task-summary-action" onClick={() => showReview()}>Inspect activity</button>
          ) : canResume && confirmResume !== openKey ? (
            <button type="button" className="ka-task-summary-action" disabled={resuming} onClick={askToResume}>
              {resuming ? "Continuing…" : "Continue from saved progress"}
            </button>
          ) : !running && (reviewAction || hasResponse) && (
            <button type="button" id="task-review-action" className="ka-task-summary-action" aria-expanded={reviewAction ? reviewing : undefined}
              onClick={() => reviewAction ? reviewing ? setOpenReview("") : showReview() : readResponse()}>
              {stopped ? "See details" : reviewAction ? "Review result" : "Read response"}<Icon.Chevron size={14} />
            </button>
          )}
        </div>
        {handoffTarget && <TaskHandoff
          key={JSON.stringify([sessionId, handoffTarget.turn, handoffTarget.kind, handoffTarget.item])}
          session={sessionId} target={handoffTarget} openChannels={() => openSettings("channels")} />}
        {canResume && confirmResume === openKey && (
          <div id="confirm-task-continuation" tabIndex={-1} className="ka-task-summary-review-actions" role="group" aria-label="Confirm continuation">
            <span>Continue in a new turn linked to this checkpoint.</span>
            <button type="button" className="ka-task-summary-action" onClick={() => void resumeTask()}>Confirm continuation</button>
            <button type="button" className="ka-task-summary-action" onClick={() => setConfirmResume("")}>Cancel</button>
          </div>
        )}
        {legacyPaths.length > 0 && (
          <div className="ka-task-summary-files" aria-label="Result files" role="group">
            {legacyPaths.map(path => (
              <button key={path} type="button" title={path} className="ka-task-summary-file" onClick={() => onOpenFile(path)}>
                <Icon.File size={15} /><span>{path.split("/").at(-1)}</span>
              </button>
            ))}
          </div>
        )}
        {canResume && !reviewing && (hasFiles || hasResponse) && (
          <div className="ka-task-summary-review-actions">
            <button type="button" className="ka-task-summary-action" onClick={() => showReview()}>Review saved work</button>
          </div>
        )}
        {reviewing && (
          <div id="task-review-details" ref={reviewPanel} tabIndex={-1} className="ka-task-summary-review" role="region" aria-label="Result details">
            <div className="ka-task-review-heading">
              <strong>{stopped ? "Saved work and activity" : "Result details"}</strong>
              <button type="button" className="ka-icon-btn" aria-label="Close result details" onClick={closeReview}><Icon.Close size={15} /></button>
            </div>
            {review.loading && <p role="status">Checking the saved result…</p>}
            {review.error && <p role="status">{saved ? "Showing the last saved details." : "Saved details are unavailable."}</p>}
            {(unknownDelivery || unknownAction || delivery?.reason) && <div className="ka-task-summary-evidence">
              <strong>{unknownDelivery ? "Delivery could not be confirmed" : unknownAction ? "An action needs verification" : "Delivery details"}</strong>
              <p>{delivery?.reason || (unknownAction ? "Review the recorded activity before continuing." : "The last receipt did not confirm delivery.")}</p>
            </div>}
            {recordedAction && <div className="ka-task-summary-evidence">
              <strong>{toolChipKind(recordedAction.name)}</strong>
              <ToolDetails card={recordedAction} />
            </div>}
            {stopped && !unknownAction && detail && <p>{detail}</p>}
            {!!saved?.files.length && <div className="ka-task-summary-review-group" aria-label={incomplete ? "Saved files" : "Result files"}>
              <strong>{incomplete ? "Saved files" : "Result files"}</strong>
              <ul>
                {saved.files.map(file => {
                  const href = inboxFileLink(sessionId, file);
                  const name = file.path.split("/").at(-1);
                  return <li key={file.path}>{href
                    ? <a href={href} target="_blank" rel="noopener noreferrer" title={file.path}><Icon.File size={15} aria-hidden="true" />{name}</a>
                    : <span title={file.path}><Icon.File size={15} aria-hidden="true" />{name} <small>Version unavailable</small></span>}</li>;
                })}
              </ul>
            </div>}
            {!!saved?.sources.length && <div className="ka-task-summary-review-group" aria-label="Sources consulted">
              <strong>Sources consulted</strong>
              <ul>{saved.sources.map(source => <li key={source.url}><a href={source.url} target="_blank" rel="noreferrer">{source.title}</a></li>)}</ul>
            </div>}
            {saved?.response && !response && <div className="chat-markdown ka-task-saved-response"
              onClick={event => {
                if ((event.target as HTMLElement).closest("[data-saved-task-file]")) {
                  event.preventDefault();
                  focusTaskElement(reviewPanel.current?.querySelector<HTMLElement>(".ka-task-summary-review-group a"));
                }
              }}
              dangerouslySetInnerHTML={{ __html: savedTaskResponseHtml(renderMarkdownHtml(saved.response, sessionId)) }} />}
            <div className="ka-task-summary-review-actions">
              {response && <button type="button" className="ka-task-summary-action" onClick={readResponse}>
                {unknownAction || stopped ? "Open recorded activity" : "Read response"}
              </button>}
              {canRevise && <button type="button" className="ka-task-summary-action" onClick={requestRevision}>
                <Icon.FileEdit size={14} aria-hidden="true" />Request revision
              </button>}
            </div>
          </div>
        )}
        {specialists.length > 0 && (
          <div className="ka-task-summary-specialists">
            <Icon.Jobs size={15} aria-hidden="true" />
            <div className="ka-task-summary-specialist-copy">
              <strong>{waitingSpecialist ? "Specialist needs input" : activeSpecialists.length
                ? `${activeSpecialists.length} ${activeSpecialists.length === 1 ? "specialist still active" : "specialists still active"}`
                : reviewSpecialist ? "Specialist needs review" : "Specialist contributions"}</strong>
              {specialist && <span>{workerName(specialist)} <span aria-hidden="true">/</span> {workerStatus(specialist)}</span>}
            </div>
            {onToggleSpecialists && <button type="button" className="ka-task-summary-action" aria-expanded={specialistsExpanded}
              aria-controls="delegated-agents" onClick={onToggleSpecialists}>
              Specialists <Icon.Chevron size={14} />
            </button>}
          </div>
        )}
      </div>
    </section>
  );
}

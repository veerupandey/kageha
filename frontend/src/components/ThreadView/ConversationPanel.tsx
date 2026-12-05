import { useEffect, useRef } from "react";
import { useAppStore } from "../../store";
import { ApprovalBanner } from "../ApprovalBanner";
import { MessageList } from "../MessageList";
import { MiniComposer } from "./MiniComposer";
import { DelegatedWork } from "../DelegatedWork";
import type { DurableJob } from "../DurableJobs";
import { isEarlyStopLabel } from "../../lib/runStatus";
import { TaskSummary } from "./TaskSummary";
import { useInboxVisit } from "../../lib/useInboxVisit";
import { focusTaskRequest, focusTaskElement } from "../../lib/taskFocus";
import { isApprovalSuppressed } from "../../store/helpers";
import type { InboxTarget } from "../../lib/workInbox";
import type { TruthSnapshot } from "../../lib/sessionTruth";
import { agentKey, useAgentValue } from "../../lib/agentContinuity";

export function ConversationPanel({ onInspectWorker, onOpenFile, onOpenInboxBrowser, inboxTarget, truth }: {
  onInspectWorker?: (job: DurableJob) => void;
  onOpenFile?: (path: string) => void;
  onOpenInboxBrowser?: (handoffId: string) => void;
  inboxTarget?: InboxTarget | null;
  truth?: TruthSnapshot;
}) {
  const sessionId = useAppStore(s => s.sessionId);
  const pending = useAppStore(s => s.pendingApproval);
  const refreshing = useAppStore(s => s.sessionRefreshing);
  const messages = useAppStore((s) => s.messages);
  const error = useAppStore((s) => s.error);
  const clearError = useAppStore((s) => s.clearError);
  const openCanvasItem = useAppStore((s) => s.openCanvasItem);
  const [specialistsExpanded, setSpecialistsExpanded] = useAgentValue(agentKey(sessionId || "", "dock-expanded"), false);
  const errorShownInConversation = Boolean(error && messages.some(message =>
    message.role === "assistant" && !message.streaming && !isEarlyStopLabel(message.statusLabel) && message.failureCause === error));
  const visit = useInboxVisit(sessionId, inboxTarget);
  const resultTurn = inboxTarget?.kind === "result" ? inboxTarget.turn : undefined;
  const resultDelivery = resultTurn && visit?.delivery ? { turn: resultTurn, label: visit.delivery } : undefined;
  const requestFocus = useRef<string | undefined>(undefined);

  const isDecision = inboxTarget?.kind === "approval" || inboxTarget?.kind === "question";
  const requestKey = inboxTarget && sessionId && JSON.stringify([sessionId, inboxTarget.kind, inboxTarget.turn, inboxTarget.id]);
  const pendingSession = pending?.sessionId || pending?.session_id;
  const requestMatches = Boolean(isDecision && sessionId && pending && !isApprovalSuppressed(sessionId, pending) &&
    pending.approval_id === inboxTarget.id && (!pending.turn_id || pending.turn_id === inboxTarget.turn) &&
    (!pendingSession || pendingSession === sessionId));

  useEffect(() => {
    if (!inboxTarget || !sessionId || !requestKey) {
      requestFocus.current = undefined;
      return;
    }
    if (visit?.status !== "match" || refreshing || inboxTarget.kind === "result") return;
    if (requestFocus.current === requestKey) return;
    if (inboxTarget.kind === "browser" && onOpenInboxBrowser) {
      requestFocus.current = requestKey;
      onOpenInboxBrowser(inboxTarget.id);
    } else if (requestMatches && pending) {
      requestFocus.current = requestKey;
      if (!focusTaskRequest(messages, pending, sessionId)) focusTaskElement(document.getElementById("conversation"));
    }
  }, [inboxTarget, sessionId, visit?.status, refreshing, onOpenInboxBrowser, requestMatches, pending, messages, requestKey]);

  const notice = inboxTarget && !resultTurn && !refreshing && visit && visit.status !== "checking" && (
    visit.status === "unavailable" ? "Couldn’t verify this inbox request. Refresh Work Inbox to check its status." :
    visit.status === "missing" || (isDecision && !requestMatches && requestFocus.current !== requestKey)
      ? "This inbox request has changed or is no longer pending. You’re viewing the current task." : null
  );


  return (
    <div className="ka-conversation-panel relative flex min-h-0 flex-1 flex-col overflow-hidden">
      <TaskSummary onOpenFile={onOpenFile || openCanvasItem} inboxDelivery={resultDelivery} truth={truth}
        resultTurn={resultTurn} onOpenBrowser={onOpenInboxBrowser}
        specialistsExpanded={specialistsExpanded} onToggleSpecialists={() => setSpecialistsExpanded(open => !open)} />
      {notice && <p role="status" className="ka-inbox-task-notice">{notice}</p>}
      <section
        className="ka-conversation min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 py-3 sm:px-4 sm:py-4"
        id="conversation"
        tabIndex={0}
        aria-label="Conversation"
      >
        <MessageList messages={messages} inboxResultTurn={resultTurn} inboxDelivery={resultDelivery?.label} />
      </section>

      <div id="conversation-navigation" className="ka-conversation-navigation" />

      <DelegatedWork onInspectWorker={onInspectWorker} summaryExpanded={specialistsExpanded} />

      <div id="thread-approval" className="shrink-0 max-h-[45dvh] overflow-y-auto" aria-live="polite" tabIndex={-1}>
        <ApprovalBanner />
      </div>

      {error && !errorShownInConversation && (
        <p
          className="flex items-start gap-3 border-t border-[var(--color-danger)]/20 bg-[var(--color-danger-soft)] px-4 py-2 text-sm text-[var(--color-danger)]"
          role="alert"
        >
          <span className="min-w-0 flex-1">{error}</span>
          <button
            type="button"
            className="shrink-0 underline-offset-2 hover:underline"
            onClick={clearError}
          >
            Dismiss
          </button>
        </p>
      )}

      <div className="ka-composer-slot shrink-0">
        <MiniComposer />
      </div>
    </div>
  );
}

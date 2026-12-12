import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  AppWindow, ArrowDown, Check, ChevronRight, Copy, Download, ExternalLink,
  FileArchive, FileAudio, FileCode2, FileImage, FileText, FileVideo,
  Globe, Maximize2, Pencil, RotateCw,
} from "lucide-react";
import type { AnsweredQuestionGroup, ApprovalRequest, Attachment, ChatMessage, SessionRun, TaskPlan, ToolCall, TurnTrace } from "../../lib/types";
import { classifyMediaKind, sessionFileUrl, type MediaKind } from "../../lib/sessionFiles";
import { useAppStore } from "../../store/appStore";
import { useCopyState } from "../inspector/canvasShared";
import { Markdown } from "./Markdown";
import { ApprovalCard, BrowserHandoffCard, ComputerHandoffCard } from "./ApprovalCard";
import { isActiveBrowserHandoff } from "./toolFormat";
import {
  classifySystemNotice, formatTurnError, parseCanvasActionMessage, stripSyntheticAttachmentsBlock,
} from "./messageFormat";
import { QuestionCard, type QuestionDraft } from "./QuestionCard";
import { WorkProgressBlock } from "./WorkProgressBlock";

const InlineWidgetStrip = lazy(() =>
  import("./InlineWidgetStrip").then((m) => ({ default: m.InlineWidgetStrip })),
);
const EMPTY_APPROVALS: ApprovalRequest[] = [];
const EMPTY_TOOLS: ToolCall[] = [];

function mergeAnsweredQuestions(...sources: Array<AnsweredQuestionGroup[] | undefined>): AnsweredQuestionGroup[] | undefined {
  const merged: AnsweredQuestionGroup[] = [];
  const seen = new Set<string>();
  for (const list of sources) {
    for (const group of list ?? []) {
      if (!seen.has(group.id)) { seen.add(group.id); merged.push(group); }
    }
  }
  return merged.length > 0 ? merged : undefined;
}

const ACTION_CHIP_CLS =
  "inline-flex items-center gap-1 rounded-md px-1.5 py-1 text-[13px] text-[var(--text-secondary)] transition hover:bg-[var(--surface)] hover:text-[var(--text)]";
const ICON_ACTION_CLS =
  "inline-flex h-6 w-6 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--surface)] hover:text-[var(--text)]";
const MEDIA_ICON_BTN_CLS =
  "inline-flex items-center rounded p-1 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]";
const ATTACHMENT_ICONS: Record<Exclude<MediaKind, null>, typeof FileText> = {
  image: FileImage, video: FileVideo, audio: FileAudio, archive: FileArchive, code: FileCode2,
};
const DEFAULT_SPEAKER_RE = /^(kageha|assistant)$/i;
const SHORT_MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"] as const;

function formatRelativeTimestamp(ts?: number): string | null {
  if (typeof ts !== "number" || !Number.isFinite(ts) || ts <= 0) return null;
  const ms = ts > 1e12 ? ts : ts * 1000;
  const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diffSec < 45) return "just now";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  const d = new Date(ms);
  return `${SHORT_MONTHS[d.getMonth()]} ${d.getDate()}`;
}

function IconCopyButton({ text, className = ICON_ACTION_CLS }: { text: string; className?: string }) {
  const { copied, copy } = useCopyState();
  const label = copied ? "Copied" : "Copy";
  return (
    <button type="button" onClick={() => copy(text)} title={label} aria-label={label} className={className}>
      {copied ? <Check className="h-3 w-3 text-[var(--success)]" /> : <Copy className="h-3 w-3" />}
    </button>
  );
}

function normalizeAttachment(item: Attachment | string, sessionId: string | null) {
  const path = typeof item === "string" ? item : item.path || "";
  const cleanPath = path.replace(/^\/+/, "");
  const fallbackName = cleanPath.split("/").pop() || cleanPath || "File";
  const label = typeof item === "string" ? fallbackName : item.filename || item.name || fallbackName;
  const rawUrl = typeof item === "string" ? undefined : item.url;
  const directUrl = /^(?:https:\/\/|data:(?:image|video|audio)\/|blob:|\/?api\/(?:sessions\/|project\/file\?))/i.test(path)
    ? path.startsWith("api/") ? `/${path}` : path
    : undefined;
  return { path: directUrl ? "" : cleanPath, label, url: rawUrl || directUrl || (cleanPath && sessionId ? sessionFileUrl(sessionId, cleanPath) : "#") };
}

function AttachmentIcon({ label }: { label: string }) {
  const kind = classifyMediaKind(label);
  const Icon = kind ? ATTACHMENT_ICONS[kind] : FileText;
  return <Icon className="h-3.5 w-3.5 text-[var(--accent)]" />;
}

function WorkEvent({ message, sessionId }: { message: ChatMessage; sessionId: string | null }) {
  const openFile = (path: string) => useAppStore.getState().openFileInInspector(path);
  if (message.job_reply_id !== undefined) return (
    <div className="space-y-1 text-[13px] text-[var(--text-secondary)]">
      <p>{message.speaker?.name || "Worker report"}</p>
      <Markdown text={message.text} variant="reasoning" sessionId={sessionId} onOpenFile={openFile} />
      {message.attachments?.length ? <AttachmentCards attachments={message.attachments} sessionId={sessionId} /> : null}
    </div>
  );
  const action = parseCanvasActionMessage(message.text);
  return <p className="text-[13px] text-[var(--text-secondary)]">{action
    ? [action.label, ...action.entries.map((e) => `${e.key}: ${e.value}`)].join(" · ")
    : classifySystemNotice(message)?.summary}</p>;
}

function ImageCard({ att, onOpenFile, onOpenFull }: {
  att: { path: string; label: string; url: string };
  onOpenFile: (path: string) => void;
  onOpenFull: (att: { url: string; label: string }) => void;
}) {
  const [broken, setBroken] = useState(false);
  if (broken) return null;
  return (
    <div className="group/img w-fit max-w-[min(100%,320px)] overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]">
      <button type="button" onClick={() => onOpenFull(att)} className="relative block max-w-full cursor-zoom-in" title={`View ${att.label} full screen`}>
        <img src={att.url} alt={att.label} loading="lazy" decoding="async" onError={() => setBroken(true)} className="h-auto max-h-56 w-auto max-w-full object-contain" />
        <span aria-hidden="true" className="pointer-events-none absolute right-2 top-2 flex h-7 w-7 items-center justify-center rounded-lg bg-[var(--surface-elevated)] text-[var(--text)] opacity-0 transition group-hover/img:opacity-100">
          <Maximize2 className="h-3.5 w-3.5" />
        </span>
      </button>
      <div className="flex w-0 min-w-full items-center justify-between gap-1.5 border-t border-[var(--border)] px-2.5 py-1.5 text-[11px] text-[var(--text-secondary)]">
        <button type="button" onClick={() => (att.path ? onOpenFile(att.path) : onOpenFull(att))} className="min-w-0 flex-1 truncate text-left font-medium hover:text-[var(--text)]" title={att.path ? `Preview ${att.path} in Files` : att.label}>{att.label}</button>
        <div className="flex shrink-0 items-center gap-0.5">
          <button type="button" onClick={() => onOpenFull(att)} className={MEDIA_ICON_BTN_CLS} title="Full screen" aria-label={`Full screen ${att.label}`}><Maximize2 className="h-3 w-3" /></button>
          <a href={att.url} target="_blank" rel="noopener noreferrer" className={MEDIA_ICON_BTN_CLS} title={`Open ${att.label} in new tab`} aria-label={`Open ${att.label} in new tab`}><ExternalLink className="h-3 w-3" /></a>
          <a href={att.url} download={att.label} className="inline-flex items-center rounded p-1 text-[var(--accent)] hover:bg-[var(--surface-hover)]" title={`Download ${att.label}`} aria-label={`Download ${att.label}`}><Download className="h-3 w-3" /></a>
        </div>
      </div>
    </div>
  );
}

function AttachmentCards({ attachments, sessionId }: { attachments: (Attachment | string)[]; sessionId: string | null }) {
  const [showAllFiles, setShowAllFiles] = useState(false);
  const [capturesOpen, setCapturesOpen] = useState(false);
  const normalized = attachments.map((raw, idx) => {
    const att = normalizeAttachment(raw, sessionId);
    const mime = typeof raw === "string" ? "" : raw.mime || raw.content_type || "";
    const dataMime = att.url.match(/^data:([^;,]+)/i)?.[1] ?? "";
    const kind = att.url !== "#" ? classifyMediaKind(att.label, mime || dataMime) || classifyMediaKind(att.url.split(/[?#]/, 1)[0]) : null;
    const isBrowserCapture = kind === "image" && (att.path.startsWith("artifacts/browser/") || /^shot-\d+\.(?:png|jpe?g|webp|gif)$/i.test(att.label));
    return { att, idx, kind, isMedia: kind === "image" || kind === "video" || kind === "audio", isBrowserCapture };
  });
  const browserCaptures = normalized.filter((x) => x.isBrowserCapture);
  const mediaItems = normalized.filter((x) => x.isMedia && !x.isBrowserCapture);
  const fileItems = normalized.filter((x) => !x.isMedia);
  const visibleFiles = showAllFiles ? fileItems : fileItems.slice(0, 3);
  const hiddenCount = fileItems.length - visibleFiles.length;
  const openFile = (path: string) => useAppStore.getState().openFileInInspector(path);
  const openFull = (att: { url: string; label: string }) =>
    useAppStore.getState().openLightbox({ src: att.url, alt: att.label, downloadName: att.label });

  return (
    <div className="mt-3 space-y-2">
      {browserCaptures.length > 0 && (
        <div className="space-y-2">
          <button type="button" aria-expanded={capturesOpen} onClick={() => setCapturesOpen((v) => !v)} className="inline-flex items-center gap-1.5 rounded-md py-1 text-left text-[13px] text-[var(--text-muted)] transition hover:text-[var(--text-secondary)]">
            <Globe className="h-3.5 w-3.5 shrink-0" />
            <span>{browserCaptures.length === 1 ? "Browser capture · 1 screenshot" : `Browser captures · ${browserCaptures.length} screenshots`}</span>
            <ChevronRight className={`h-3 w-3 shrink-0 transition-transform ${capturesOpen ? "rotate-90" : ""}`} />
          </button>
          {capturesOpen && <div className="flex flex-wrap items-start gap-2">{browserCaptures.map(({ att, idx }) => <ImageCard key={att.path || idx} att={att} onOpenFile={openFile} onOpenFull={openFull} />)}</div>}
        </div>
      )}
      <div className="flex flex-wrap items-start gap-2">
        {[...mediaItems, ...visibleFiles].map(({ att, idx, kind }) => {
          if (kind === "image") return <ImageCard key={att.path || idx} att={att} onOpenFile={openFile} onOpenFull={openFull} />;
          if (kind === "video") {
            return (
              <div key={att.path || idx} className="w-full max-w-[420px] overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]">
                <video src={att.url} controls preload="metadata" className="max-h-64 w-full bg-[var(--code-bg)]" />
                <div className="flex items-center justify-between gap-2 border-t border-[var(--border)] px-2.5 py-1.5 text-[11px] text-[var(--text-secondary)]">
                  <button type="button" onClick={() => att.path && openFile(att.path)} className="truncate font-medium hover:text-[var(--text)]">{att.label}</button>
                  <a href={att.url} download={att.label} className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[var(--accent)] hover:bg-[var(--surface-hover)]"><Download className="h-3 w-3" /> Download</a>
                </div>
              </div>
            );
          }
          if (kind === "audio") {
            return (
              <div key={att.path || idx} className="w-full max-w-[380px] rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-2.5">
                <div className="mb-1.5 flex items-center justify-between gap-2 text-xs">
                  <span className="inline-flex items-center gap-1.5 truncate font-medium text-[var(--text)]"><AttachmentIcon label={att.label} /><span className="truncate">{att.label}</span></span>
                  <a href={att.url} download={att.label} className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-[var(--accent)] hover:bg-[var(--surface-hover)]"><Download className="h-3 w-3" /></a>
                </div>
                <audio src={att.url} controls preload="metadata" className="w-full" />
              </div>
            );
          }
          return (
            <div key={att.path || idx} className="inline-flex items-center overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] text-xs text-[var(--text)] transition hover:border-[var(--border-strong)] hover:bg-[var(--surface)]">
              <button type="button" onClick={() => (att.path ? openFile(att.path) : att.url !== "#" ? window.open(att.url, "_blank", "noopener,noreferrer") : undefined)} title={att.path || att.label} className="inline-flex items-center gap-2 px-3 py-1.5">
                <AttachmentIcon label={att.label} />
                <span className="max-w-[220px] truncate font-medium">{att.label}</span>
              </button>
              {att.url !== "#" && (
                <a href={att.url} download={att.label} title={`Download ${att.label}`} className="border-l border-[var(--border)] px-2 py-1.5 text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
                  <Download className="h-3.5 w-3.5" />
                </a>
              )}
            </div>
          );
        })}
        {hiddenCount > 0 && (
          <button type="button" onClick={() => setShowAllFiles(true)} className="inline-flex items-center rounded-xl border border-dashed border-[var(--border-strong)] bg-[var(--bg-subtle)] px-3 py-1.5 text-xs font-medium text-[var(--text-secondary)] transition hover:border-[var(--accent)] hover:text-[var(--text)]">
            +{hiddenCount} more {hiddenCount === 1 ? "file" : "files"}
          </button>
        )}
        {showAllFiles && fileItems.length > 3 && (
          <button type="button" onClick={() => setShowAllFiles(false)} className="inline-flex items-center rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1.5 text-xs text-[var(--text-muted)] transition hover:text-[var(--text)]">
            Show less
          </button>
        )}
      </div>
    </div>
  );
}

interface LiveRowContext {
  run: SessionRun; tools: ToolCall[]; activePlan: TaskPlan | null;
  approvals: ApprovalRequest[]; questionDrafts: Map<string, QuestionDraft>;
}

const UserMessageRow = memo(function UserMessageRow({
  message, sessionId, openFile,
}: {
  message: ChatMessage; sessionId: string | null; openFile: (path: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const hasAttachments = Boolean(message.attachments?.length);
  const displayText = stripSyntheticAttachmentsBlock(message.text || "", hasAttachments);
  const isLongPrompt = Boolean(displayText && (displayText.length > 380 || displayText.split("\n").length > 6));
  const clamped = isLongPrompt && !expanded;

  const normalizedAttachments = useMemo(
    () =>
      (message.attachments ?? []).map((raw, idx) => {
        const att = normalizeAttachment(raw, sessionId);
        const mime = typeof raw === "string" ? "" : raw.mime || raw.content_type || "";
        const kind = att.url !== "#" ? classifyMediaKind(att.label, mime) : null;
        return { att, idx, isImage: kind === "image" };
      }),
    [message.attachments, sessionId],
  );
  const imageAttachments = normalizedAttachments.filter((a) => a.isImage);
  const fileAttachments = normalizedAttachments.filter((a) => !a.isImage);

  return (
    <div className="group flex flex-col items-end py-2.5">
      {imageAttachments.length > 0 && (
        <div className="mb-1.5 flex flex-wrap justify-end gap-1.5">
          {imageAttachments.map(({ att, idx }) => (
            <button
              key={att.path || idx}
              type="button"
              onClick={() => useAppStore.getState().openLightbox({ src: att.url, alt: att.label, downloadName: att.label })}
              title={att.label}
              className="group/thumb relative h-16 w-16 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] transition hover:border-[var(--border-strong)]"
            >
              <img src={att.url} alt={att.label} loading="lazy" decoding="async" className="h-full w-full object-cover" />
            </button>
          ))}
        </div>
      )}
      {(displayText || fileAttachments.length > 0 || message.steering) && (
      <div className="max-w-[85%] rounded-2xl bg-[var(--user-bubble)] px-4 py-2.5 text-[14px] leading-[1.6] text-[var(--text)]">
        {fileAttachments.length > 0 && (
          <div className={`${displayText ? "mb-2" : ""} flex flex-wrap gap-1.5`}>
            {fileAttachments.map(({ att, idx }) => (
              <button key={att.path || idx} type="button" onClick={() => att.path && openFile(att.path)} className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1 text-[12px] text-[var(--text-secondary)] transition hover:border-[var(--border-strong)] hover:text-[var(--text)]">
                <AttachmentIcon label={att.label} />
                <span className="max-w-[200px] truncate">{att.label}</span>
              </button>
            ))}
          </div>
        )}
        {displayText && (
          <div
            data-clamped={clamped ? "true" : undefined}
            onClick={() => {
              if (clamped && !window.getSelection()?.toString()) setExpanded(true);
            }}
            style={
              clamped
                ? {
                    maskImage: "linear-gradient(to bottom, black 78%, transparent 100%)",
                    WebkitMaskImage: "linear-gradient(to bottom, black 78%, transparent 100%)",
                  }
                : undefined
            }
            className={`whitespace-pre-wrap break-words ${clamped ? "max-h-[140px] cursor-pointer overflow-hidden" : ""}`}
          >
            {displayText}
          </div>
        )}
        {isLongPrompt && (
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => setExpanded((v) => !v)}
            className="mt-1 inline-flex items-center text-[11px] font-medium text-[var(--text-muted)] transition hover:text-[var(--text)]"
          >
            {expanded ? "Show less" : "Show more"}
          </button>
        )}
        {message.steering && (
          <div className="mt-1 text-[12px] text-[var(--text-muted)]">
            {message.steering === "pending" ? "Queued to steer active turn" : "Steered mid-turn"}
          </div>
        )}
      </div>
      )}
      {displayText && (
        <div className="mt-1 flex items-center gap-0.5 opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100">
          <IconCopyButton text={displayText} />
          <button
            type="button"
            title="Edit"
            aria-label="Edit"
            onClick={() => { useAppStore.getState().setComposerDraft(displayText); document.getElementById("composer-prompt")?.focus(); }}
            className={ICON_ACTION_CLS}
          >
            <Pencil className="h-3 w-3" />
          </button>
        </div>
      )}
    </div>
  );
});

const MessageRow = memo(function MessageRow({
  message, sessionId, trace, isLastMessage, hasPendingQuestion, taskPlan, answeredQuestions, live, computerHandoff, events, retryMessage,
}: {
  message: ChatMessage; sessionId: string | null; trace?: TurnTrace; isLastMessage: boolean;
  hasPendingQuestion: boolean; taskPlan?: TurnTrace["taskPlan"]; answeredQuestions?: AnsweredQuestionGroup[];
  live?: LiveRowContext; computerHandoff?: Record<string, unknown> | null; events: ChatMessage[]; retryMessage?: ChatMessage;
}) {
  const openFile = useCallback((path: string) => useAppStore.getState().openFileInInspector(path), []);

  if (message.role === "user") return <UserMessageRow message={message} sessionId={sessionId} openFile={openFile} />;

  const isStreaming = live?.run.status === "streaming";
  const isLiveWork = isStreaming || live?.run.status === "waiting_approval";
  const failed = !isLiveWork && Boolean(live?.run.error || live?.run.failure_code || message.failure_code || ["error", "failed", "cancelled", "interrupted"].includes(message.result_status ?? "") || (message.result_status === "waiting_input" && !hasPendingQuestion));
  const rawBody = live?.run.liveText || message.text;
  const bodyText = failed ? rawBody.split(/\n\s*\n/).filter((part) => !/^(something went wrong|an? (?:unexpected )?error occurred|Kageha (?:stopped|reached|lost)|This took longer|I reached this request|The (?:AI provider|tools did not)|An earlier step|(?:please\s+)?(?:say|send|type)\s+["'“‘]?continue)/i.test(part.trim())).join("\n\n") : rawBody;
  const combinedTrace: TurnTrace | undefined =
    trace || (message.tools?.length || message.thinking ? { tools: message.tools ?? EMPTY_TOOLS, reasoning: message.thinking ?? "" } : undefined);
  const tools = live?.tools.length ? live.tools : combinedTrace?.tools ?? EMPTY_TOOLS;
  const plan = live?.activePlan ?? taskPlan;
  const errorLine = failed ? formatTurnError(live?.run.error || (bodyText !== rawBody ? rawBody : ""), { ...message, failure_code: live?.run.failure_code ?? message.failure_code, failure_detail: live?.run.failure_detail ?? message.failure_detail, tools, plan }) : "";
  const rawSpeaker = message.speaker?.name?.trim() || "";
  const customSpeakerName = rawSpeaker && !DEFAULT_SPEAKER_RE.test(rawSpeaker) ? rawSpeaker : null;
  const relativeTime = formatRelativeTimestamp(message.created_at);
  const showFooter = !isLiveWork && Boolean(bodyText || relativeTime);

  return (
    <article className="group space-y-3 py-6">
      {customSpeakerName && (
        <div className="text-[11px] font-medium text-[var(--text-muted)]">
          {customSpeakerName}
        </div>
      )}

      <WorkProgressBlock
        mode={isLiveWork ? "live" : "completed"}
        plan={plan}
        tools={tools}
        reasoning={live?.run.liveThinking || combinedTrace?.reasoning}
        timeline={live?.run.timeline?.length ? live.run.timeline : combinedTrace?.timeline}
        answeredQuestions={answeredQuestions}
        hasLiveAnswer={Boolean(isLiveWork && bodyText.trim())}
        workers={live?.run.workers}
        startedAt={isLiveWork ? live?.run.startedAt : undefined}
        durationSec={isLiveWork ? undefined : combinedTrace?.durationSec}
        activityLabel={isLiveWork ? (isStreaming ? live?.run.activityLabel || "Working…" : live?.run.activityLabel) : undefined}
        sessionId={sessionId}
        failed={failed || events.some((e) => e.result_status === "error" || e.result_status === "failed")}
      >
        {events.length > 0 ? events.map((event, i) => <WorkEvent key={event.message_id || event.id || i} message={event} sessionId={sessionId} />) : null}
      </WorkProgressBlock>

      {bodyText.trim() && <Markdown text={bodyText} streaming={Boolean(isStreaming)} sessionId={sessionId} onOpenFile={openFile} />}
      {failed && (
        <div className="flex items-center gap-2 text-[13px] text-[var(--text-secondary)]">
          <span className="min-w-0 truncate" title={errorLine}>{errorLine}</span>
          {isLastMessage && retryMessage && (!message.turn_id || !retryMessage.turn_id || message.turn_id === retryMessage.turn_id) && (
            <button
              type="button"
              title="Load this prompt into the composer for review"
              onClick={() => {
                const store = useAppStore.getState();
                const sid = sessionId ?? null;
                const draft = store.composerDrafts[sid ?? ""];
                if (store.activeSessionId !== sid || draft?.text || draft?.attachments.length || draft?.uploads || draft?.submitting || draft?.attempt || draft?.attachmentsOmitted) {
                  store.pushToast({ title: "Review or clear the current composer draft before loading this prompt", tone: "info" });
                  return;
                }
                store.updateComposerDraft(sid, (d) => ({
                  ...d,
                  text: retryMessage.text,
                  sendError: "",
                  attachments: retryMessage.attachments?.map((a) => (typeof a === "string" ? { path: a, filename: a.split("/").pop() || a } : a)) ?? [],
                }));
                store.pushToast({ title: "Prompt loaded into composer for review.", tone: "info" });
              }}
              className={`${ACTION_CHIP_CLS} shrink-0`}
            >
              <RotateCw className="h-3 w-3" />Review prompt
            </button>
          )}
        </div>
      )}

      {sessionId && (live?.run.inlineWidgets ?? message.widgets) && (
        <Suspense fallback={null}>
          <InlineWidgetStrip board={(live?.run.inlineWidgets ?? message.widgets)!} sessionId={sessionId} turnId={live?.run.turnId ?? message.turn_id} />
        </Suspense>
      )}

      {live && live.approvals.length > 0 && (
        <div className="space-y-2">
          {live.approvals.map((approval) =>
            approval.action === "ask_human" && sessionId
              ? <QuestionCard key={`${sessionId}:${approval.approval_id}`} sessionId={sessionId} question={approval} drafts={live.questionDrafts} />
              : <ApprovalCard key={`${sessionId}:${approval.approval_id}`} approval={approval} />,
          )}
        </div>
      )}

      {live && sessionId && isActiveBrowserHandoff(live.run.browserHandoff) && (
        <BrowserHandoffCard sessionId={sessionId} handoff={live.run.browserHandoff} />
      )}

      {sessionId && isActiveBrowserHandoff(computerHandoff) && (
        <ComputerHandoffCard sessionId={sessionId} handoff={computerHandoff} turnIdle={!isLiveWork} />
      )}

      {message.preview && sessionId && (
        <div className="mt-2.5">
          <button
            type="button"
            onClick={() => {
              const p = message.preview!;
              const store = useAppStore.getState();
              if (p.dir_path) void store.openPreviewInInspector(sessionId, { dir_path: p.dir_path, title: p.title ?? undefined });
              else if (p.port) void store.openPreviewInInspector(sessionId, { port: p.port, job_id: p.job_id ?? undefined, title: p.title ?? undefined });
              else store.openStageTab("preview");
            }}
            className="inline-flex items-center gap-2 rounded-md py-1 text-[13px] text-[var(--text-secondary)] transition hover:text-[var(--text)]"
          >
            <AppWindow className="h-3.5 w-3.5 shrink-0" />
            <span>Open preview · {message.preview.title || "Interactive App"}</span>
          </button>
        </div>
      )}

      {message.attachments && message.attachments.length > 0 && (
        <AttachmentCards attachments={message.attachments} sessionId={sessionId} />
      )}

      {showFooter && (
        <div className="flex items-center gap-1 pt-1 text-[12px] text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100">
          {bodyText && <IconCopyButton text={bodyText} />}
          {relativeTime && <span className="tabular-nums">{relativeTime}</span>}
        </div>
      )}
    </article>
  );
});

export function MessageList({ sessionId, messages, run: runProp }: { sessionId: string | null; messages: ChatMessage[]; run?: SessionRun }) {
  const storeRun = useAppStore((s) => (sessionId ? s.runsById[sessionId] : undefined));
  const run = runProp ?? storeRun;
  const tracesBySession = useAppStore((s) => (sessionId ? s.tracesBySession[sessionId] : undefined));
  const detailAnsweredByTurn = useAppStore((s) => (sessionId ? s.detailsById[sessionId]?.answered_questions : undefined));
  const scrollRef = useRef<HTMLDivElement>(null);
  const [stickToBottom, setStickToBottom] = useState(true);
  const userScrolledUpRef = useRef(false);

  const liveTools = useMemo(() => (run ? run.toolOrder.map((id) => run.tools[id]).filter(Boolean) : EMPTY_TOOLS), [run]);
  const questionDrafts = useRef(new Map<string, QuestionDraft>());
  const approvals = useMemo(
    () => run?.pendingApprovals ?? (run?.pendingApproval ? [run.pendingApproval] : EMPTY_APPROVALS),
    [run?.pendingApprovals, run?.pendingApproval],
  );
  const activeHandoff = isActiveBrowserHandoff(run?.browserHandoff) ? run?.browserHandoff ?? null : null;
  const activeComputerHandoff = isActiveBrowserHandoff(run?.computerHandoff) ? run?.computerHandoff ?? null : null;
  const activePlan = run?.turnId && run.taskPlan?.turn_id === run.turnId && run.status !== "idle" ? run.taskPlan : null;
  const hasLiveTail = Boolean(run && (run.status !== "idle" || run.liveText || run.liveThinking || approvals.length || activeHandoff || (run.answeredQuestions?.length ?? 0) > 0));
  const liveTurnId = run?.turnId ?? approvals[0]?.turn_id;

  const rows = useMemo(() => {
    type RowItem = { key: string; message: ChatMessage; events: ChatMessage[]; attachLive: boolean; retryMessage?: ChatMessage };
    const items: RowItem[] = [];
    const seenKeys = new Set<string>();
    const assistantByTurn = new Map<string, RowItem>();
    let lastAssistant: RowItem | undefined;
    let pending: ChatMessage[] = [];
    let retryMessage: ChatMessage | undefined;
    let attachedLive = false;
    for (let index = 0; index < messages.length; index++) {
      const message = messages[index];
      if (message.job_reply_id !== undefined || classifySystemNotice(message) || (message.role === "user" && parseCanvasActionMessage(message.text))) {
        const owner = message.turn_id ? assistantByTurn.get(message.turn_id) : undefined;
        if (owner) owner.events.push(message);
        else pending.push(message);
        continue;
      }
      if (message.role === "user") {
        if (/^continue[.!…]*$/i.test(message.text.trim()) && ["error", "failed", "cancelled", "interrupted"].includes(lastAssistant?.message.result_status ?? "")) continue;
        if (lastAssistant && pending.length) { lastAssistant.events.push(...pending); pending = []; }
        if (!message.steering) retryMessage = message;
      }
      const base = `${message.role}:${message.turn_id ?? message.message_id ?? message.id ?? index}`;
      const key = seenKeys.has(base) ? `${base}:${index}` : base;
      seenKeys.add(key);
      const attachLive = Boolean(hasLiveTail && liveTurnId && message.role === "assistant" && message.turn_id === liveTurnId);
      if (attachLive) attachedLive = true;
      const item: RowItem = {
        key,
        message,
        events: message.role === "assistant" ? pending.splice(0) : [],
        attachLive,
        retryMessage,
      };
      items.push(item);
      if (message.role === "assistant") {
        lastAssistant = item;
        if (message.turn_id) assistantByTurn.set(message.turn_id, item);
      }
    }
    if (hasLiveTail && !attachedLive && run) {
      const tail: RowItem = { key: liveTurnId ? `assistant:${liveTurnId}` : "live-tail", message: { role: "assistant", text: run.liveText, turn_id: liveTurnId ?? undefined }, events: [], attachLive: true, retryMessage };
      items.push(tail);
      lastAssistant = tail;
    }
    if (pending.length) {
      if (lastAssistant) lastAssistant.events.push(...pending);
      else items.push({ key: "work-events", message: { role: "assistant", text: "" }, events: pending, attachLive: false });
    }
    return items;
  }, [messages, hasLiveTail, liveTurnId, run?.liveText, Boolean(run)]);

  const virtualizer = useVirtualizer({
    count: rows.length,
    getItemKey: (index) => rows[index]?.key ?? index,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 112,
    overscan: 8,
  });

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    if (el.scrollHeight - el.scrollTop - el.clientHeight < 90) {
      userScrolledUpRef.current = false;
      setStickToBottom(true);
    } else if (userScrolledUpRef.current) {
      setStickToBottom(false);
    }
  };

  useEffect(() => {
    userScrolledUpRef.current = false;
    // eslint-disable-next-line react/set-state-in-effect
    setStickToBottom(true);
  }, [sessionId]);

  const liveHeight = hasLiveTail ? virtualizer.getTotalSize() : 0;
  useEffect(() => {
    if (!stickToBottom || userScrolledUpRef.current) return;
    const raf = window.requestAnimationFrame(() => {
      const el = scrollRef.current;
      if (el && !userScrolledUpRef.current && el.scrollHeight - el.scrollTop - el.clientHeight > 1) el.scrollTop = el.scrollHeight;
    });
    return () => window.cancelAnimationFrame(raf);
  }, [sessionId, stickToBottom, liveHeight, rows.length, run?.liveText, run?.toolOrder.length, run?.timeline?.length, run?.pendingApproval]);

  return (
    <div className="relative min-h-0 flex-1">
      <div
        ref={scrollRef}
        onWheel={(e) => { if (e.deltaY < 0) userScrolledUpRef.current = true; }}
        onTouchMove={() => { userScrolledUpRef.current = true; }}
        onScroll={handleScroll}
        className="h-full overflow-y-auto px-4 pt-3 pb-10"
      >
        <div className="relative mx-auto w-full max-w-[740px]" style={{ height: `${virtualizer.getTotalSize()}px` }}>
          {virtualizer.getVirtualItems().map((vRow) => {
            const row = rows[vRow.index];
            if (!row) return null;
            const liveContext: LiveRowContext | undefined =
              row.attachLive && run ? { run, tools: liveTools, activePlan, approvals, questionDrafts: questionDrafts.current } : undefined;
            const msgTrace = row.message.turn_id ? tracesBySession?.[row.message.turn_id] : undefined;
            const rowAnsweredQuestions = mergeAnsweredQuestions(
              row.message.answered_questions,
              row.message.turn_id ? detailAnsweredByTurn?.[row.message.turn_id] : undefined,
              liveContext?.run.answeredQuestions,
            );
            const isLastRow = vRow.index === rows.length - 1;
            const rowComputerHandoff = activeComputerHandoff && row.message.role === "assistant" && (row.attachLive || isLastRow)
              ? activeComputerHandoff
              : null;
            return (
              <div key={vRow.key} data-index={vRow.index} ref={virtualizer.measureElement} style={{ position: "absolute", top: 0, left: 0, width: "100%", transform: `translateY(${vRow.start}px)` }}>
                <MessageRow
                  message={row.message}
                  sessionId={sessionId}
                  trace={msgTrace}
                  taskPlan={row.message.turn_id === run?.taskPlan?.turn_id ? run?.taskPlan ?? undefined : msgTrace?.taskPlan}
                  answeredQuestions={rowAnsweredQuestions}
                  isLastMessage={isLastRow && !["streaming", "waiting_approval"].includes(run?.status ?? "")}
                  hasPendingQuestion={isLastRow && approvals.some((a) => a.action === "ask_human" && (!a.turn_id || a.turn_id === row.message.turn_id))}
                  events={row.events}
                  retryMessage={row.retryMessage}
                  live={liveContext}
                  computerHandoff={rowComputerHandoff}
                />
              </div>
            );
          })}
        </div>
      </div>

      {!stickToBottom && (
        <button
          type="button"
          aria-label="Jump to latest"
          title="Jump to latest"
          onClick={() => {
            userScrolledUpRef.current = false;
            setStickToBottom(true);
            scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: "smooth" });
          }}
          className="absolute bottom-3 left-1/2 flex h-8 w-8 -translate-x-1/2 items-center justify-center rounded-full border border-[var(--border-strong)] bg-[var(--surface-elevated)]/95 text-[var(--text-secondary)] shadow-lg backdrop-blur-md transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
        >
          <ArrowDown className="h-4 w-4" />
        </button>
      )}
    </div>
  );
}

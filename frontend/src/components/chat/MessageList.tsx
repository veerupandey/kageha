import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  AlertTriangle, AppWindow, ArrowDown, ArrowRight, Check, ChevronRight, Copy, Crosshair, Download, ExternalLink,
  FileArchive, FileAudio, FileCode2, FileImage, FileText, FileVideo,
  Globe, Pencil, Play, RotateCw, Slash,
} from "lucide-react";
import type { AnsweredQuestionGroup, ApprovalRequest, Attachment, ChatMessage, SessionRun, TaskPlan, ToolCall, TurnTrace } from "../../lib/types";
import { classifyMediaKind, safeRelativeSessionPath, sessionFileUrl, type MediaKind } from "../../lib/sessionFiles";
import { useAppStore } from "../../store/appStore";
import { useCopyState } from "../inspector/canvasShared";
import { Markdown, parseMarkdown, resolveSessionFileHref } from "./Markdown";
import { ApprovalCard, BrowserHandoffCard, ComputerHandoffCard } from "./ApprovalCard";
import { isActiveBrowserHandoff } from "./toolFormat";
import {
  classifySystemNotice, formatTurnError, INTERRUPTED_TURN, parseCanvasActionMessage, stripSyntheticAttachmentsBlock,
} from "./messageFormat";
import { QuestionCard, type QuestionDraft } from "./QuestionCard";
import { WorkProgressBlock } from "./WorkProgressBlock";
import { focusSpatialTarget, parseSpatialPrefix } from "../shell/SpatialLayer";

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

type NormAtt = { key: string; path: string; label: string; url: string; kind: MediaKind };

function safeDirectUrl(raw: string, sessionId: string | null): string | undefined {
  const s = raw.trim();
  if (!s) return undefined;
  const api = s.match(/^\/?api\/sessions\/([^/]+)\/files\/(.+)$/i);
  if (api) return sessionId && api[1] === sessionId ? resolveSessionFileHref(s, sessionId)?.url : undefined;
  if (/^(?:https:\/\/|data:(?:image|video|audio)\/|blob:|\/?api\/project\/file\?)/i.test(s)) return s.startsWith("api/") ? `/${s}` : s;
  return undefined;
}

function normalizeAttachment(item: Attachment | string, sessionId: string | null): NormAtt | null {
  const rawPath = (typeof item === "string" ? item : item.path || "").trim();
  const rawUrl = typeof item === "string" ? "" : (item.url || "").trim();
  const resolved = resolveSessionFileHref(rawPath || rawUrl, sessionId);
  const direct = safeDirectUrl(rawUrl, sessionId) ?? safeDirectUrl(rawPath, sessionId);
  const isSessionApi = /^\/?api\/sessions\//i.test(rawPath);
  const path = resolved ? resolved.path : !direct && !isSessionApi && rawPath && !/^[a-z]+:/i.test(rawPath) ? (safeRelativeSessionPath(rawPath) ?? "") : "";
  const url = direct || resolved?.url || (path && sessionId ? sessionFileUrl(sessionId, path) : "");
  if (!path && !url) return null;
  const fallbackName = path.split("/").pop() || path || url.split(/[?#]/, 1)[0].split("/").pop() || "File";
  const label = (typeof item === "string" ? fallbackName : item.filename || item.name || fallbackName) || "File";
  const mime = typeof item === "string" ? "" : item.mime || item.content_type || "";
  const dataMime = url.match(/^data:([^;,]+)/i)?.[1] ?? "";
  const kind = url ? classifyMediaKind(label, mime || dataMime) || classifyMediaKind(url.split(/[?#]/, 1)[0]) : null;
  return { key: path || url, path, label, url: url || "#", kind };
}

function uniqueAttachments(list: (Attachment | string)[] | undefined, sessionId: string | null): NormAtt[] {
  const seen = new Set<string>();
  const out: NormAtt[] = [];
  for (const raw of list ?? []) {
    const att = normalizeAttachment(raw, sessionId);
    if (att && !seen.has(att.key)) { seen.add(att.key); out.push(att); }
  }
  return out;
}

const openLightboxAtt = (att: NormAtt) =>
  useAppStore.getState().openLightbox({ src: att.url, alt: att.label, downloadName: att.label });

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
      {message.attachments?.length ? <AttachmentCards attachments={message.attachments} sessionId={sessionId} messageText={message.text} /> : null}
    </div>
  );
  const action = parseCanvasActionMessage(message.text);
  return <p className="text-[13px] text-[var(--text-secondary)]">{action
    ? [action.label, ...action.entries.map((e) => `${e.key}: ${e.value}`)].join(" · ")
    : classifySystemNotice(message)?.summary}</p>;
}

const IMAGE_PREVIEWS = 4;
const PLAYER_PREVIEWS = 1;
const PLAYER_STEP = 3;
const FILE_PREVIEWS = 5;
const PAGE_SIZE = 12;

function hasRefMatch(set: Set<string> | undefined, path: string, allPaths: Set<string>): boolean {
  if (!set || !path) return false;
  if (set.has(path)) return true;
  const rel = path.replace(/^workspace\//, "");
  return rel !== path && !allPaths.has(rel) && set.has(rel);
}

function MediaFooter({ att, onOpenFile, onOpenFull }: { att: NormAtt; onOpenFile: (p: string) => void; onOpenFull?: (a: NormAtt) => void }) {
  const onLabel = () => {
    if (att.path) onOpenFile(att.path);
    else if (onOpenFull) onOpenFull(att);
    else if (att.url !== "#") window.open(att.url, "_blank", "noopener,noreferrer");
  };
  return (
    <div className="flex w-0 min-w-full items-center justify-between gap-1.5 border-t border-[var(--border)] px-2.5 py-1.5 text-[11px] text-[var(--text-secondary)]">
      <button type="button" onClick={onLabel} className="min-w-0 flex-1 truncate text-left font-medium hover:text-[var(--text)]" title={att.path ? `Preview ${att.path} in Files` : att.label}>{att.label}</button>
      {att.url !== "#" && (
        <div className="flex shrink-0 items-center gap-0.5">
          <a href={att.url} target="_blank" rel="noopener noreferrer" className={MEDIA_ICON_BTN_CLS} title={`Open ${att.label} in new tab`} aria-label={`Open ${att.label} in new tab`}><ExternalLink className="h-3 w-3" /></a>
          <a href={att.url} download={att.label} className="inline-flex items-center rounded p-1 text-[var(--accent)] hover:bg-[var(--surface-hover)]" title={`Download ${att.label}`} aria-label={`Download ${att.label}`}><Download className="h-3 w-3" /></a>
        </div>
      )}
    </div>
  );
}

function FileChip({ att, onOpenFile }: { att: NormAtt; onOpenFile: (p: string) => void }) {
  return (
    <div className="inline-flex items-center overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] text-xs text-[var(--text)] transition hover:border-[var(--border-strong)] hover:bg-[var(--surface)]">
      <button type="button" onClick={() => (att.path ? onOpenFile(att.path) : att.url !== "#" ? window.open(att.url, "_blank", "noopener,noreferrer") : undefined)} title={att.path || att.label} className="inline-flex items-center gap-2 px-3 py-1.5">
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
}

function ImageCard({ att, onOpenFile, onOpenFull }: { att: NormAtt; onOpenFile: (p: string) => void; onOpenFull: (a: NormAtt) => void }) {
  const [broken, setBroken] = useState(false);
  if (broken) return <FileChip att={att} onOpenFile={onOpenFile} />;
  return (
    <div className="w-fit max-w-[min(100%,320px)] overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]">
      <button type="button" onClick={() => onOpenFull(att)} className="block max-w-full cursor-zoom-in" title={`View ${att.label} full screen`}>
        <img src={att.url} alt={att.label} loading="lazy" decoding="async" onError={() => setBroken(true)} className="h-auto max-h-56 w-auto max-w-full object-contain" />
      </button>
      <MediaFooter att={att} onOpenFile={onOpenFile} onOpenFull={onOpenFull} />
    </div>
  );
}

function AttachmentGroup({ items, initial, step = PAGE_SIZE, noun, renderItem }: {
  items: NormAtt[]; initial: number; step?: number; noun: [string, string]; renderItem: (att: NormAtt, index: number) => React.ReactNode;
}) {
  const [limit, setLimit] = useState(initial);
  if (!items.length) return null;
  const shown = Math.min(limit, items.length);
  const left = items.length - shown;
  return (
    <div className="flex flex-wrap items-start gap-2">
      {items.slice(0, shown).map(renderItem)}
      {left > 0 && (
        <button type="button" onClick={() => setLimit((n) => n + step)} className="inline-flex items-center rounded-xl border border-dashed border-[var(--border-strong)] bg-[var(--bg-subtle)] px-3 py-1.5 text-xs font-medium text-[var(--text-secondary)] transition hover:border-[var(--accent)] hover:text-[var(--text)]">
          +{left} more {left === 1 ? noun[0] : noun[1]}
        </button>
      )}
      {shown > initial && (
        <button type="button" aria-label={`Show fewer ${noun[1]}`} onClick={() => setLimit(initial)} className="inline-flex items-center rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1.5 text-xs text-[var(--text-muted)] transition hover:text-[var(--text)]">
          Show less
        </button>
      )}
    </div>
  );
}

function AttachmentCards({ attachments, sessionId, messageText, streaming }: {
  attachments: (Attachment | string)[]; sessionId: string | null; messageText?: string; streaming?: boolean;
}) {
  const [capturesOpen, setCapturesOpen] = useState(false);
  const parsed = useMemo(() => (!streaming && messageText ? parseMarkdown(messageText, sessionId) : null), [streaming, messageText, sessionId]);
  const deduped = useMemo(() => uniqueAttachments(attachments, sessionId), [attachments, sessionId]);
  const allPaths = useMemo(() => new Set(deduped.map((a) => a.path).filter(Boolean)), [deduped]);

  const players: NormAtt[] = [];
  const images: NormAtt[] = [];
  const files: NormAtt[] = [];
  const browserCaptures: NormAtt[] = [];
  for (const att of deduped) {
    if (att.kind === "image" && hasRefMatch(parsed?.images, att.path, allPaths)) continue;
    const isRef = hasRefMatch(parsed?.refs, att.path, allPaths);
    if (att.kind === "video" || att.kind === "audio") players.push(att);
    else if (att.kind === "image") {
      const rel = att.path.replace(/^workspace\//, "");
      const isCapture = !isRef && (rel.startsWith("artifacts/browser/") || /^shot-\d+\.(?:png|jpe?g|webp|gif)$/i.test(att.label));
      (isCapture ? browserCaptures : images).push(att);
    } else files.push(att);
  }
  if (!players.length && !images.length && !files.length && !browserCaptures.length) return null;
  const openFile = (path: string) => useAppStore.getState().openFileInInspector(path);

  return (
    <div className="mt-3 space-y-2">
      <AttachmentGroup items={players} initial={PLAYER_PREVIEWS} step={PLAYER_STEP} noun={["recording", "recordings"]} renderItem={(att, i) => (
        <div key={att.key} className={`w-full ${att.kind === "video" ? "max-w-[420px]" : "max-w-[380px]"} overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]`}>
          {att.kind === "video"
            ? <video src={att.url} controls preload={i === 0 ? "metadata" : "none"} className="max-h-64 w-full bg-[var(--code-bg)]" />
            : <div className="p-2.5"><audio src={att.url} controls preload={i === 0 ? "metadata" : "none"} className="w-full" /></div>}
          <MediaFooter att={att} onOpenFile={openFile} />
        </div>
      )} />
      <AttachmentGroup items={images} initial={IMAGE_PREVIEWS} noun={["image", "images"]} renderItem={(att) => <ImageCard key={att.key} att={att} onOpenFile={openFile} onOpenFull={openLightboxAtt} />} />
      <AttachmentGroup items={files} initial={FILE_PREVIEWS} noun={["file", "files"]} renderItem={(att) => <FileChip key={att.key} att={att} onOpenFile={openFile} />} />
      {browserCaptures.length > 0 && (
        <div className="space-y-2">
          <button type="button" aria-expanded={capturesOpen} onClick={() => setCapturesOpen((v) => !v)} className="inline-flex items-center gap-1.5 rounded-md py-1 text-left text-[13px] text-[var(--text-muted)] transition hover:text-[var(--text-secondary)]">
            <Globe className="h-3.5 w-3.5 shrink-0" />
            <span>{browserCaptures.length === 1 ? "Browser capture · 1 screenshot" : `Browser captures · ${browserCaptures.length} screenshots`}</span>
            <ChevronRight className={`h-3 w-3 shrink-0 transition-transform ${capturesOpen ? "rotate-90" : ""}`} />
          </button>
          {capturesOpen && <AttachmentGroup items={browserCaptures} initial={PAGE_SIZE} noun={["screenshot", "screenshots"]} renderItem={(att) => <ImageCard key={att.key} att={att} onOpenFile={openFile} onOpenFull={openLightboxAtt} />} />}
        </div>
      )}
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
  const rawDisplayText = stripSyntheticAttachmentsBlock(message.text || "", hasAttachments);
  const { refs: spatialRefs, body: displayText } = useMemo(() => parseSpatialPrefix(rawDisplayText), [rawDisplayText]);
  const isLongPrompt = Boolean(displayText && (displayText.length > 380 || displayText.split("\n").length > 6));
  const clamped = isLongPrompt && !expanded;

  const normalizedAttachments = useMemo(() => uniqueAttachments(message.attachments, sessionId), [message.attachments, sessionId]);
  const imageAttachments = normalizedAttachments.filter((a) => a.kind === "image");
  const fileAttachments = normalizedAttachments.filter((a) => a.kind !== "image");

  const msgId = message.message_id || message.id || (message.turn_id ? `user-${message.turn_id}` : undefined);
  return (
    <div data-message-id={msgId} data-message-role="user" className="group flex flex-col items-end py-2.5">
      {imageAttachments.length > 0 && (
        <div className="mb-1.5 flex flex-wrap justify-end gap-1.5">
          {imageAttachments.map((att) => (
            <button key={att.key} type="button" onClick={() => openLightboxAtt(att)} title={att.label} className="group/thumb relative h-16 w-16 overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] transition hover:border-[var(--border-strong)]">
              <img src={att.url} alt={att.label} loading="lazy" decoding="async" className="h-full w-full object-cover" />
            </button>
          ))}
        </div>
      )}
      {(displayText || spatialRefs.length > 0 || fileAttachments.length > 0 || message.steering) && (
      <div className="max-w-[88%] rounded-[18px] rounded-br-md border border-[var(--border)] bg-[var(--user-bubble)] [overflow-wrap:anywhere] px-4 py-2.5 text-[14px] leading-[1.6] text-[var(--text)]">
        {spatialRefs.length > 0 && (
          <div data-testid="message-spatial-refs" className={`${displayText || fileAttachments.length ? "mb-2" : ""} flex flex-wrap items-center gap-1.5`}>
            {spatialRefs.map((ref, i) => (
              <span key={`${ref.kind}:${ref.id}:${i}`} className="inline-flex items-center gap-1.5">
                {i > 0 && <ArrowRight className="h-3 w-3 text-cyan-400/75" />}
                <button
                  type="button"
                  onClick={() => focusSpatialTarget(ref)}
                  title={`Jump to ${ref.label}`}
                  className="inline-flex items-center gap-1 rounded-md border border-cyan-400/40 bg-cyan-500/10 px-2 py-0.5 text-[12px] font-medium text-cyan-200 transition hover:border-cyan-300/70 hover:bg-cyan-500/20 hover:text-white"
                >
                  <Crosshair className="h-3 w-3 text-cyan-300" />
                  <span className="max-w-[180px] truncate">{ref.label}</span>
                </button>
              </span>
            ))}
          </div>
        )}
        {fileAttachments.length > 0 && (
          <div className={`${displayText ? "mb-2" : ""} flex flex-wrap gap-1.5`}>
            {fileAttachments.map((att) => (
              <button key={att.key} type="button" onClick={() => att.path && openFile(att.path)} className="inline-flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1 text-[12px] text-[var(--text-secondary)] transition hover:border-[var(--border-strong)] hover:text-[var(--text)]">
                <AttachmentIcon label={att.label} />
                <span className="max-w-[200px] truncate">{att.label}</span>
              </button>
            ))}
          </div>
        )}
        {displayText && (
          <div
            data-clamped={clamped ? "true" : undefined}
            onClick={() => { if (clamped && !window.getSelection()?.toString()) setExpanded(true); }}
            style={clamped ? { maskImage: "linear-gradient(to bottom, black 78%, transparent 100%)", WebkitMaskImage: "linear-gradient(to bottom, black 78%, transparent 100%)" } : undefined}
            className={`whitespace-pre-wrap break-words ${clamped ? "max-h-[140px] cursor-pointer overflow-hidden" : ""}`}
          >
            {displayText}
          </div>
        )}
        {isLongPrompt && (
          <button type="button" aria-expanded={expanded} onClick={() => setExpanded((v) => !v)} className="mt-1 inline-flex items-center text-[11px] font-medium text-[var(--text-muted)] transition hover:text-[var(--text)]">
            {expanded ? "Show less" : "Show more"}
          </button>
        )}
        {message.steering && <div className="mt-1 text-[12px] text-[var(--text-muted)]">{message.steering === "pending" ? "Sending at next step" : "Steered mid-turn"}</div>}
      </div>
      )}
      {rawDisplayText && (
        <div className="mt-1 flex items-center gap-0.5 opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100">
          <IconCopyButton text={rawDisplayText} />
          <button type="button" title="Edit" aria-label="Edit" onClick={() => { useAppStore.getState().setComposerDraft(displayText || rawDisplayText); document.getElementById("composer-prompt")?.focus(); }} className={ICON_ACTION_CLS}>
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
  const inlineWidgets = live?.run.inlineWidgets ?? message.widgets;
  const failed = !isLiveWork && Boolean(live?.run.error || live?.run.failure_code || message.failure_code || ["error", "failed", "cancelled", "interrupted"].includes(message.result_status ?? "") || (message.result_status === "waiting_input" && !hasPendingQuestion));
  const rawBody = live?.run.liveText || message.text;
  const bodyText = failed ? rawBody.split(/\n\s*\n/).filter((part) => !/^(something went wrong|an? (?:unexpected )?error occurred|Kageha (?:stopped|reached|lost|restarted)|This took longer|I reached this request|The (?:AI provider|tools did not)|An earlier step|(?:please\s+)?(?:say|send|type)\s+["'“‘]?continue)/i.test(part.trim())).join("\n\n") : rawBody;
  const combinedTrace: TurnTrace | undefined =
    trace || (message.tools?.length || message.thinking ? { tools: message.tools ?? EMPTY_TOOLS, reasoning: message.thinking ?? "" } : undefined);
  const tools = live?.tools.length ? live.tools : combinedTrace?.tools ?? EMPTY_TOOLS;
  const plan = live?.activePlan ?? taskPlan;
  const errorLine = failed ? formatTurnError(live?.run.error || (bodyText !== rawBody ? rawBody : ""), { ...message, failure_code: live?.run.failure_code ?? message.failure_code, failure_detail: live?.run.failure_detail ?? message.failure_detail, tools, plan }) : "";
  const interrupted = errorLine.startsWith(INTERRUPTED_TURN);
  const rawSpeaker = message.speaker?.name?.trim() || "";
  const customSpeakerName = rawSpeaker && !DEFAULT_SPEAKER_RE.test(rawSpeaker) ? rawSpeaker : null;
  const relativeTime = formatRelativeTimestamp(message.created_at);
  const showFooter = !isLiveWork && Boolean(bodyText || relativeTime);

  const msgId = message.message_id || message.id || message.turn_id || undefined;
  return (
    <article data-message-id={msgId} data-message-role="assistant" className={interrupted && !bodyText.trim() ? "group space-y-2 py-2" : "group space-y-3 py-4"}>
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
      {failed && (() => {
        const isCancelled = message.result_status === "cancelled" || /^cancelled$/i.test(errorLine.trim());
        const canContinue = Boolean(isLastMessage && sessionId && message.turn_id && message.resume?.allowed);
        const canReview = Boolean(isLastMessage && retryMessage && (!message.turn_id || !retryMessage.turn_id || message.turn_id === retryMessage.turn_id));
        const nextIdx = canContinue && plan?.steps?.length
          ? plan.steps.findIndex((s) => s.status === "in_progress" || s.status === "failed" || s.status === "pending")
          : -1;
        const continueLabel = nextIdx >= 0 ? `Continue from step ${nextIdx + 1}` : "Continue";
        const Icon = isCancelled ? Slash : AlertTriangle;
        if (interrupted && !canContinue && !canReview) {
          return <p className="text-[13px] text-[var(--text-muted)]">{errorLine}</p>;
        }
        const subdued = isCancelled || interrupted;
        return (
          <div className={`kageha-fade-in flex flex-wrap items-center justify-between gap-3 rounded-xl border px-3.5 py-2.5 text-[13px] ${
            subdued
              ? "border-[var(--border-strong)] bg-[var(--surface)]/70 text-[var(--text-secondary)]"
              : "border-[var(--danger)]/25 bg-[var(--danger-soft)]/55 text-[var(--text)]"
          }`}>
            <div className="flex min-w-0 flex-1 items-center gap-2.5">
              <span aria-hidden="true" className={`flex h-6 w-6 shrink-0 items-center justify-center rounded-lg ${
                subdued ? "bg-[var(--surface-hover)] text-[var(--text-muted)]" : "bg-[var(--danger)]/15 text-[var(--danger)]"
              }`}>
                <Icon className="h-3.5 w-3.5" />
              </span>
              <span className="min-w-0 break-words leading-snug" title={errorLine}>{errorLine}</span>
            </div>
            {(canContinue || canReview) && (
              <div className="flex flex-wrap shrink-0 items-center gap-1.5">
                {canContinue && (
                  <button
                    type="button"
                    title="Resume from the last saved checkpoint without repeating completed steps"
                    onClick={() => void useAppStore.getState().resumeTurn(sessionId!, message.turn_id!, { label: continueLabel, taskPlan: plan ?? null })}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-[var(--accent)] px-3 py-1.5 text-xs font-medium text-[var(--bg)] shadow-xs transition hover:bg-[var(--accent-strong)]"
                  >
                    <Play className="h-3 w-3 fill-current" />{continueLabel}
                  </button>
                )}
                {canReview && (
                  <button
                    type="button"
                    title="Load this prompt into the composer for review"
                    onClick={() => {
                      const store = useAppStore.getState();
                      const sid = sessionId ?? null;
                      const draft = store.composerDrafts[sid ?? ""];
                      if (store.activeSessionId !== sid || draft?.text || draft?.attachments.length || draft?.uploads || draft?.submitting) {
                        store.pushToast({ title: "Review or clear the current composer draft before loading this prompt", tone: "info" });
                        return;
                      }
                      store.updateComposerDraft(sid, (d) => ({
                        ...d,
                        text: retryMessage!.text,
                        sendError: "",
                        attachments: retryMessage!.attachments?.map((a) => (typeof a === "string" ? { path: a, filename: a.split("/").pop() || a } : a)) ?? [],
                      }));
                      store.pushToast({ title: "Prompt loaded into composer for review.", tone: "info" });
                    }}
                    className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 py-1.5 text-xs font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                  >
                    <RotateCw className="h-3 w-3" />Review prompt
                  </button>
                )}
              </div>
            )}
          </div>
        );
      })()}

      {sessionId && inlineWidgets && (
        <Suspense fallback={null}>
          <InlineWidgetStrip board={inlineWidgets} sessionId={sessionId} turnId={live?.run.turnId ?? message.turn_id} />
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
        <AttachmentCards attachments={message.attachments} sessionId={sessionId} messageText={bodyText} streaming={Boolean(isStreaming)} />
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
  const detailTaskPlan = useAppStore((s) => (sessionId ? s.detailsById[sessionId]?.task_plan : undefined));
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
  const activePlan = run?.taskPlan && run.status !== "idle" && (!run.turnId || run.taskPlan.turn_id === run.turnId) ? run.taskPlan : null;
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

  const lastScrollTopRef = useRef(0);
  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const prevTop = lastScrollTopRef.current;
    const nextTop = el.scrollTop;
    lastScrollTopRef.current = nextTop;
    const delta = nextTop - prevTop;
    const distFromBottom = el.scrollHeight - nextTop - el.clientHeight;
    if (delta < -2) {
      userScrolledUpRef.current = true;
      setStickToBottom(false);
      return;
    }
    if (distFromBottom <= 16 || (delta > 0 && distFromBottom < 72)) {
      userScrolledUpRef.current = false;
      setStickToBottom(true);
    } else if (userScrolledUpRef.current) {
      setStickToBottom(false);
    }
  };

  useEffect(() => {
    userScrolledUpRef.current = false;
    lastScrollTopRef.current = 0;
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
                  taskPlan={
                    row.message.turn_id && row.message.turn_id === run?.taskPlan?.turn_id
                      ? run?.taskPlan ?? undefined
                      : row.message.turn_id && row.message.turn_id === detailTaskPlan?.turn_id
                        ? detailTaskPlan ?? undefined
                        : msgTrace?.taskPlan
                  }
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
          type="button" aria-label="Jump to latest" title="Jump to latest"
          onClick={() => { userScrolledUpRef.current = false; setStickToBottom(true); scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: "smooth" }); }}
          className="absolute bottom-3 left-1/2 flex h-8 w-8 -translate-x-1/2 items-center justify-center rounded-full border border-[var(--border-strong)] bg-[var(--surface-elevated)]/95 text-[var(--text-secondary)] shadow-lg backdrop-blur-md transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
        >
          <ArrowDown className="h-4 w-4" />
        </button>
      )}
    </div>
  );
}

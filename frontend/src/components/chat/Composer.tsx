import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import * as Popover from "@radix-ui/react-popover";
import {
  ArrowUp, Brain, Check, ChevronDown, Crosshair, FileText, Loader2,
  Plus, Settings2, Shield, Square, X,
} from "lucide-react";
import { api, makeClientRequestId } from "../../lib/api";
import type { SessionFileEntry, SessionRun } from "../../lib/types";
import { EMPTY_COMPOSER_DRAFT, getAuthGeneration, useAppStore, type ComposerDraft } from "../../store/appStore";
import { LiveFooterControls, LiveStatusStrip, useLiveSession } from "./LiveBar";
import { ModelPicker } from "../shared/ModelPicker";
import { focusSpatialTarget, formatSpatialPrefix } from "../shell/SpatialLayer";

const AUTONOMY_MODES = [
  { id: "full", label: "Full", desc: "Autonomous routine work; confirms irreversible sends & payments" },
  { id: "auto", label: "Auto", desc: "Auto-approves safe reads & workspace edits" },
  { id: "ask", label: "Ask", desc: "Prompts before side-effecting tool calls" },
] as const;

const EFFORT_META: Record<string, { label: string; desc: string }> = {
  none: { label: "None", desc: "Minimal latency, no thinking" },
  minimal: { label: "Minimal", desc: "Lightest thinking budget" },
  low: { label: "Low", desc: "Fast responses, light reasoning" },
  medium: { label: "Medium", desc: "Balanced speed and depth" },
  high: { label: "High", desc: "Deeper multi-step reasoning" },
  xhigh: { label: "Extra high", desc: "Thorough reasoning for hard tasks" },
  max: { label: "Max", desc: "Maximum reasoning depth" },
  ultra: { label: "Ultra", desc: "Deepest available reasoning" },
};

function effortLabel(effort: string): string {
  return EFFORT_META[effort]?.label ?? effort.charAt(0).toUpperCase() + effort.slice(1);
}

const PILL_TRIGGER_CLS =
  "h-7 items-center gap-1 rounded-md px-2 text-[13px] text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]";

const menuItemClass = (active: boolean) =>
  active
    ? "bg-[var(--surface-active)] font-medium text-[var(--text)]"
    : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]";

function ComposerPopover({
  open, onOpenChange, trigger, contentClassName, align = "start", children,
}: { open: boolean; onOpenChange: (open: boolean) => void; trigger: ReactNode; contentClassName: string; align?: "start" | "end"; children: ReactNode }) {
  return (
    <Popover.Root open={open} onOpenChange={onOpenChange}>
      <Popover.Trigger asChild>{trigger}</Popover.Trigger>
      <Popover.Portal>
        <Popover.Content side="top" align={align} sideOffset={8} className={`z-50 max-h-[min(70vh,var(--radix-popover-content-available-height))] overflow-y-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] shadow-2xl ${contentClassName}`}>
          {children}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

function runApprovalState(run?: SessionRun) {
  const approvals = run?.pendingApprovals ?? (run?.pendingApproval ? [run.pendingApproval] : []);
  const pendingBlockingQuestion = approvals.find((a) => a.action === "ask_human" && a.nonblocking !== true) ?? null;
  const waitingForPermission = approvals.some((a) => a.action !== "ask_human" && a.nonblocking !== true);
  return {
    isStreaming: run?.status === "streaming",
    pendingBlockingQuestion,
    waitingForPermission,
    waitingForInput: Boolean(pendingBlockingQuestion) && !waitingForPermission,
  };
}

function canSubmitDraft(draft: ComposerDraft, waitingForPermission: boolean): boolean {
  return !draft.deleting && !draft.submitting && !draft.uploads && !waitingForPermission;
}

function updateDraftByOwner(
  authGen: number,
  owner: string | undefined,
  update: (cur: ComposerDraft) => ComposerDraft,
) {
  if (getAuthGeneration() !== authGen) return;
  const entry = Object.entries(useAppStore.getState().composerDrafts).find(([, d]) => d.owner === owner);
  if (entry) useAppStore.getState().updateComposerDraft(entry[0] || null, update);
}

export function Composer() {
  const liveEnabled = useAppStore(s => s.meta?.features?.live);
  const activeSessionId = useAppStore((s) => s.activeSessionId);
  const activeRun = useAppStore((s) => (s.activeSessionId ? s.runsById[s.activeSessionId] : undefined));
  const slashCommands = useAppStore((s) => s.slashCatalog.commands ?? []);
  const models = useAppStore((s) => s.models);
  const permissions = useAppStore((s) => s.permissions);
  const agents = useAppStore((s) => s.agents);
  const selectedModel = useAppStore((s) => s.selectedModel);
  const selectedReasoningEffort = useAppStore((s) => s.selectedReasoningEffort);
  const [executionOpen, setExecutionOpen] = useState(false);
  const executionMode = useAppStore((s) => s.executionMode);
  const harnessMode = useAppStore((s) => s.harnessMode);
  const selectedPersonaId = useAppStore((s) => s.selectedPersonaId);
  const draft = useAppStore((s) => s.composerDrafts[s.activeSessionId ?? ""] ?? EMPTY_COMPOSER_DRAFT);
  const updateDraft = useAppStore((s) => s.updateComposerDraft);
  const { text, attachments, submitting } = draft;
  const uploading = draft.uploads > 0;

  const setText = (value: string | ((prev: string) => string)) =>
    updateDraft(useAppStore.getState().activeSessionId, (cur) => ({ ...cur, text: typeof value === "string" ? value : value(cur.text), sendError: "" }));

  const [permOpen, setPermOpen] = useState(false);
  const [effortOpen, setEffortOpen] = useState(false);
  const [confirmFull, setConfirmFull] = useState(false);
  const [attachOpen, setAttachOpen] = useState(false);
  const [mentionFiles, setMentionFiles] = useState<SessionFileEntry[]>([]);
  const [menuIndex, setMenuIndex] = useState(0);

  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const live = useLiveSession(activeSessionId, Boolean(liveEnabled));

  const { isStreaming, pendingBlockingQuestion, waitingForPermission, waitingForInput } = runApprovalState(activeRun);
  const canSend = canSubmitDraft(draft, waitingForPermission);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 220)}px`;
  }, [text]);

  const slashMatches = useMemo(() => {
    if (!text.startsWith("/") || text.includes(" ")) return [];
    const q = text.slice(1).toLowerCase();
    return slashCommands.filter((c) => c.id.toLowerCase().includes(q) || c.label.toLowerCase().includes(q));
  }, [slashCommands, text]);

  const mentionQuery = useMemo(() => text.match(/(?:^|\s)@([^\s@]*)$/)?.[1] ?? null, [text]);

  useEffect(() => {
    if (mentionQuery === null) return;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void api.listProjectFiles(mentionQuery, 12)
        .then((res) => { if (!cancelled) setMentionFiles(res.files ?? []); })
        .catch(() => { if (!cancelled) setMentionFiles([]); });
    }, 120);
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [mentionQuery]);

  const activeMentionFiles = mentionQuery === null ? [] : mentionFiles;
  const showSlashMenu = slashMatches.length > 0;
  const activeMenuLen = showSlashMenu ? slashMatches.length : activeMentionFiles.length;
  const activeMenuIndex = Math.min(menuIndex, Math.max(0, activeMenuLen - 1));

  const readyModels = useMemo(() => {
    const all = models.all ?? [];
    const ready = all.filter((m) => m.ready !== false);
    return ready.length > 0 ? ready : all;
  }, [models.all]);

  const effectiveModelId = selectedModel || models.default || models.default_model || "";
  const reasoningEfforts = useMemo(() => {
    const entry = (models.all ?? []).find((m) => m.id === effectiveModelId);
    return entry?.request_capabilities?.reasoning_efforts ?? [];
  }, [models.all, effectiveModelId]);
  const activeEffort = selectedReasoningEffort && reasoningEfforts.includes(selectedReasoningEffort)
    ? selectedReasoningEffort
    : null;
  const activeEffortLabel = activeEffort ? effortLabel(activeEffort) : "Default";

  const scopedProfile = permissions?.session_id === activeSessionId && !permissions?.legacy_routine ? permissions?.profile : null;
  const currentAutonomy = scopedProfile === "full" ? "Full"
    : scopedProfile === "auto_review" ? "Routine review"
    : scopedProfile === "ask" || permissions?.scope === "ask" || permissions?.mode === "ask" ? "Ask"
    : permissions?.scope === "full" ? "Full" : "Auto";

  const ensureSession = async (): Promise<string | null> => {
    const created = await useAppStore.getState().createSession({ carryComposerDraft: true, personaId: selectedPersonaId });
    return created && useAppStore.getState().activeSessionId === created ? created : null;
  };

  const uploadFiles = async (files: FileList | File[]) => {
    const authGen = getAuthGeneration();
    const sid0 = useAppStore.getState().activeSessionId;
    const source = useAppStore.getState().composerDrafts[sid0 ?? ""] ?? EMPTY_COMPOSER_DRAFT;
    if (source.deleting || source.submitting || (!sid0 && source.uploads)) return;
    const list = Array.from(files).slice(0, Math.max(0, 8 - source.attachments.length - source.uploads));
    if (list.length < files.length) useAppStore.getState().pushToast({ title: "A message can have up to eight attachments", tone: "warning" });
    if (!list.length) return;
    updateDraft(sid0, (cur) => ({ ...cur, uploads: cur.uploads + list.length }));
    const draftOwner = useAppStore.getState().composerDrafts[sid0 ?? ""]?.owner;
    try {
      const owner = sid0 ?? (await ensureSession());
      if (!owner || getAuthGeneration() !== authGen) return;
      const results = await Promise.allSettled(list.map((file) => api.uploadFile(owner, file)));
      if (getAuthGeneration() !== authGen) return;
      const uploaded = results.flatMap((r) => (r.status === "fulfilled" ? [r.value] : []));
      updateDraftByOwner(authGen, draftOwner, (cur) => ({
        ...cur,
        attachments: [...cur.attachments, ...uploaded],
      }));
      const failure = results.find((r) => r.status === "rejected");
      if (failure) throw failure.reason;
    } catch (err) {
      if (getAuthGeneration() === authGen) {
        useAppStore.getState().pushToast({ title: "Upload failed", body: err instanceof Error ? err.message : "Could not upload file", tone: "error" });
      }
    } finally {
      updateDraftByOwner(authGen, draftOwner, (cur) => ({ ...cur, uploads: Math.max(0, cur.uploads - list.length) }));
    }
  };

  const applySlash = (cmdId: string) => {
    if (cmdId === "browser") { useAppStore.getState().openStageTab("browser"); setText(""); return; }
    setText(`/${cmdId} `);
    textareaRef.current?.focus();
  };

  const applyMention = (path: string) => {
    setText((prev) => prev.replace(/@([^\s@]*)$/, `@${path} `));
    setMentionFiles([]);
    textareaRef.current?.focus();
  };

  const saveAutonomy = async (modeId: (typeof AUTONOMY_MODES)[number]["id"], confirmFullFlag: boolean) => {
    const store = useAppStore.getState();
    setConfirmFull(false);
    setPermOpen(false);
    try {
      const permissions = await api.setPermissions(
        activeSessionId
          ? { session_id: activeSessionId, profile: modeId === "auto" ? "auto_review" : modeId, confirm_full: confirmFullFlag }
          : { mode: modeId },
      );
      if (permissions && typeof permissions === "object") {
        useAppStore.setState({ permissions });
      } else {
        void store.refreshConfig();
      }
    } catch (err) {
      store.pushToast({ title: "Could not save autonomy", body: err instanceof Error ? err.message : "Unknown error", tone: "error" });
    }
  };

  const submit = async () => {
    const authGen = getAuthGeneration();
    const store = useAppStore.getState();
    const sid0 = store.activeSessionId;
    const original = store.composerDrafts[sid0 ?? ""] ?? EMPTY_COMPOSER_DRAFT;
    const { isStreaming: isStreamingNow, pendingBlockingQuestion: pendingQuestionNow, waitingForPermission: waitingPermissionNow, waitingForInput: waitingInputNow } = runApprovalState(sid0 ? store.runsById[sid0] : undefined);
    const trimmed = original.text.trim();
    const spatialNow = store.spatialTargets;
    const spatialPrefix = formatSpatialPrefix(spatialNow);
    const composedText = spatialPrefix ? (trimmed ? `${spatialPrefix}\n\n${trimmed}` : spatialPrefix) : original.text;
    const composedTrimmed = composedText.trim();
    if (!canSubmitDraft(original, waitingPermissionNow) || (!composedTrimmed && !original.attachments.length)) return;
    if (trimmed === "/browser") { store.openStageTab("browser"); setText(""); return; }
    if (live.canSendText && composedTrimmed && !waitingInputNow && !original.attachments.length) {
      if (live.sendText(composedTrimmed)) { setText(""); if (spatialNow.length) store.clearSpatial(); }
      return;
    }
    const attachmentNote = original.attachments.map((a) => a.path || a.name || a.filename).filter(Boolean).map((p) => `- \`${p}\``).join("\n");
    const replyText = [composedTrimmed, attachmentNote ? `Attached files:\n${attachmentNote}` : ""].filter(Boolean).join("\n\n");
    // Match Rust str::trim Unicode White_Space bounds for direct question replies.
    const backendReply = replyText.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
    if (waitingInputNow && (!backendReply || new TextEncoder().encode(backendReply).length > 4096)) {
      store.pushToast({ title: "Could not send answer", body: "Answers must contain 1 to 4,096 UTF-8 bytes, including attached file references.", tone: "error" });
      return;
    }
    const mode = trimmed.match(/^\/(plan|goal)\b/i)?.[1].toLowerCase() ?? null;
    const requestId = makeClientRequestId();
    updateDraft(sid0, (cur) => ({ ...cur, submitting: true, operation: requestId, sendError: "" }));
    const owner = useAppStore.getState().composerDrafts[sid0 ?? ""]?.owner;
    const updateOwned = (update: (cur: ComposerDraft) => ComposerDraft) =>
      updateDraftByOwner(authGen, owner, (d) => (d.operation === requestId ? update(d) : d));
    try {
      const sid = sid0 ?? (await ensureSession());
      if (!sid || getAuthGeneration() !== authGen) return;
      if (isStreamingNow && !waitingInputNow && useAppStore.getState().activeSessionId !== sid) return;
      let accepted: boolean;
      if (waitingInputNow || isStreamingNow) {
        try {
          if (waitingInputNow && pendingQuestionNow) await store.answerQuestion(sid, pendingQuestionNow.approval_id, { custom_answer: replyText });
          else await store.steerMessage(composedText, { attachments: original.attachments, messageId: requestId });
        } catch (err) {
          if (getAuthGeneration() !== authGen) return;
          updateOwned((d) => ({ ...d, sendError: err instanceof Error ? err.message : "Unknown error" }));
          throw err;
        }
        if (getAuthGeneration() !== authGen) return;
        accepted = true;
      } else {
        accepted = await store.sendMessage(composedText, {
          attachments: original.attachments, mode, sessionId: sid, clientRequestId: requestId, textRevision: original.revision,
        });
        if (getAuthGeneration() !== authGen) return;
      }
      if (accepted) {
        if (spatialNow.length) useAppStore.getState().clearSpatial();
        updateOwned((cur) => ({
          ...cur,
          text: cur.revision === original.revision ? "" : cur.text,
          attachments: cur.attachments.filter((att) => !original.attachments.includes(att)),
          sendError: "",
        }));
      }
    } catch (err) {
      if (getAuthGeneration() === authGen) {
        store.pushToast({ title: isStreamingNow ? "Could not steer turn" : "Could not send message", body: err instanceof Error ? err.message : "Unknown error", tone: "error" });
      }
    } finally {
      updateOwned((cur) => ({ ...cur, submitting: false, operation: undefined }));
    }
  };

  const spatialArmed = useAppStore((s) => s.spatialArmed);
  const spatialTargets = useAppStore((s) => s.spatialTargets);
  const showStopButton = isStreaming || waitingForPermission || waitingForInput;
  const hasDraft = Boolean(text.trim() || attachments.length || spatialTargets.length);
  const attachDisabled = draft.deleting || uploading || submitting || attachments.length >= 8;
  const sendLabel = waitingForInput ? "Send answer" : live.canSendText ? "Send live message" : isStreaming ? "Send steer" : "Send message";

  return (
    <div className="relative shrink-0 bg-gradient-to-t from-[var(--bg)] via-[var(--bg)]/95 to-transparent px-4 pt-1 pb-3.5">
      <div className="mx-auto w-full max-w-[740px]">
        <div
          onDragOver={(e) => e.preventDefault()}
          onDrop={(e) => { e.preventDefault(); if (e.dataTransfer.files?.length) void uploadFiles(e.dataTransfer.files); }}
          className={`relative rounded-[20px] border bg-[var(--surface)] shadow-[var(--shadow-composer)] transition-colors focus-within:border-[var(--accent)]/60 ${
            live.active ? "kageha-live-frame border-[var(--accent-ring)]" : "border-[var(--border-strong)]"
          }`}
        >
          <LiveStatusStrip live={live} />
          {activeMenuLen > 0 && (
            <div className="absolute right-0 bottom-full left-0 mb-2 max-h-56 overflow-y-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1.5 shadow-2xl">
              {showSlashMenu
                ? slashMatches.map((cmd, idx) => (
                    <button key={cmd.id} type="button" onMouseEnter={() => setMenuIndex(idx)} onClick={() => applySlash(cmd.id)} className={`flex w-full items-center gap-2.5 rounded-md px-2.5 py-1.5 text-left text-[13px] ${menuItemClass(idx === activeMenuIndex)}`}>
                      <span className="font-mono font-medium text-[var(--accent)]">{cmd.label}</span>
                      {cmd.description && <span className="truncate text-[var(--text-muted)]">{cmd.description}</span>}
                    </button>
                  ))
                : activeMentionFiles.map((file, idx) => (
                    <button key={file.path} type="button" onMouseEnter={() => setMenuIndex(idx)} onClick={() => applyMention(file.path)} className={`flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left font-mono text-[13px] ${menuItemClass(idx === activeMenuIndex)}`}>
                      <FileText className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
                      <span className="truncate">{file.path}</span>
                    </button>
                  ))}
            </div>
          )}

          {(attachments.length > 0 || spatialTargets.length > 0 || uploading) && (
            <div className="flex flex-wrap items-center gap-1.5 px-3.5 pt-2.5">
              {spatialTargets.map((target, i) => (
                <span key={target.selector} data-testid="spatial-chip" data-spatial-control="" className="inline-flex items-center gap-1 rounded-md border border-cyan-400/45 bg-cyan-500/10 px-2 py-0.5 text-xs text-cyan-200">
                  <button
                    type="button"
                    title={`Jump to ${target.label}`}
                    onClick={() => focusSpatialTarget(target)}
                    className="inline-flex items-center gap-1.5 text-left hover:text-white"
                  >
                    <span className="font-mono text-[10px] font-bold text-cyan-300">{i === 0 ? "①" : "②"}</span>
                    {target.previewUrl && (
                      <img src={target.previewUrl} alt="" className="h-4 w-5 rounded-[3px] border border-cyan-400/40 object-cover" />
                    )}
                    <span className="max-w-[180px] truncate">{target.label}</span>
                  </button>
                  <button
                    type="button"
                    disabled={submitting}
                    aria-label={`Remove reference ${target.label}`}
                    onClick={() => useAppStore.getState().removeSpatialTarget(i)}
                    className="ml-0.5 text-cyan-300/70 hover:text-white disabled:opacity-40"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </span>
              ))}
              {spatialTargets.length === 1 && !spatialArmed && (
                <button
                  type="button"
                  data-spatial-control=""
                  onClick={() => useAppStore.getState().setSpatialArmed(true)}
                  className="inline-flex items-center gap-1 rounded-md border border-dashed border-cyan-400/45 bg-cyan-500/5 px-2 py-0.5 text-[11px] font-medium text-cyan-300 transition hover:border-cyan-300 hover:bg-cyan-500/15 hover:text-cyan-100"
                >
                  <Crosshair className="h-3 w-3" />
                  <span>Link 2nd</span>
                </button>
              )}
              {attachments.map((att, i) => (
                <span key={`${att.id || att.name || i}`} className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-xs text-[var(--text-secondary)]">
                  <FileText className="h-3 w-3 text-[var(--accent)]" />
                  <span className="max-w-[180px] truncate">{att.filename || att.name || "file"}</span>
                  <button
                    type="button"
                    disabled={submitting}
                    aria-label={`Remove ${att.filename || att.name || "attachment"}`}
                    onClick={() => updateDraft(useAppStore.getState().activeSessionId, (cur) => ({ ...cur, attachments: cur.attachments.filter((_, idx) => idx !== i) }))}
                    className="text-[var(--text-muted)] hover:text-[var(--text)] disabled:opacity-40"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </span>
              ))}
              {uploading && (
                <span role="status" className="inline-flex items-center gap-1.5 rounded-md border border-dashed border-[var(--border-strong)] bg-[var(--bg-subtle)] px-2 py-0.5 text-xs text-[var(--text-muted)]">
                  <Loader2 className="h-3 w-3 animate-spin text-[var(--accent)]" /><span>Uploading…</span>
                </span>
              )}
            </div>
          )}

          {draft.sendError && (
            <p role="status" className="px-3.5 pt-2 text-xs text-[var(--text-secondary)]">{draft.sendError}</p>
          )}

          {pendingBlockingQuestion && (
            <p id="composer-question" className="truncate px-3.5 pt-3 text-xs text-[var(--text-secondary)]" title={pendingBlockingQuestion.question || pendingBlockingQuestion.detail}>
              Replying to: {pendingBlockingQuestion.question || pendingBlockingQuestion.detail}
            </p>
          )}
          <textarea
            aria-label="Message"
            aria-describedby={pendingBlockingQuestion ? "composer-question" : undefined}
            id="composer-prompt"
            ref={textareaRef}
            rows={1}
            value={text}
            onChange={(e) => setText(e.target.value)}
            onFocus={() => live.setFocused(true)}
            onBlur={() => live.setFocused(false)}
            onPaste={(e) => { if (e.clipboardData.files?.length) { e.preventDefault(); void uploadFiles(e.clipboardData.files); } }}
            onKeyDown={(e) => {
              if (activeMenuLen > 0) {
                if (e.key === "ArrowDown") { e.preventDefault(); setMenuIndex((i) => Math.min(i + 1, activeMenuLen - 1)); return; }
                if (e.key === "ArrowUp") { e.preventDefault(); setMenuIndex((i) => Math.max(i - 1, 0)); return; }
                if (e.key === "Enter" || e.key === "Tab") {
                  e.preventDefault();
                  if (showSlashMenu) applySlash(slashMatches[activeMenuIndex]?.id ?? slashMatches[0].id);
                  else applyMention(activeMentionFiles[activeMenuIndex]?.path ?? activeMentionFiles[0].path);
                  return;
                }
              }
              if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); void submit(); }
            }}
            placeholder={
              waitingForPermission ? "Draft your next message…"
                : waitingForInput ? "Reply to question…"
                : live.canSendText ? "Speak or type to steer live session…"
                : isStreaming ? "Steer the agent…"
                : "Ask anything… (@ files, / commands)"
            }
            className="w-full resize-none bg-transparent px-3.5 pt-3 pb-2 text-sm leading-[1.55] text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none"
          />

          <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1.5 px-2.5 pb-2">
            <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1">
              <input ref={fileInputRef} type="file" multiple className="hidden" onChange={(e) => { if (e.target.files) void uploadFiles(e.target.files); e.target.value = ""; }} />
              {agents.length > 1 ? (
                <ComposerPopover open={attachOpen} onOpenChange={setAttachOpen} contentClassName="w-56 p-1.5 text-[13px]"
                  trigger={<button type="button" aria-label="Add files or persona" className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"><Plus className="h-4 w-4" /></button>}
                >
                  <button type="button" disabled={attachDisabled} onClick={() => { setAttachOpen(false); fileInputRef.current?.click(); }} className="w-full rounded-md px-2.5 py-1.5 text-left hover:bg-[var(--surface-hover)] disabled:opacity-40">Attach files</button>
                  <p className="px-2.5 pt-2 pb-1 text-xs text-[var(--text-muted)]">Persona</p>
                  {agents.map((agent) => (
                    <button key={agent.id} type="button" aria-pressed={agent.id === selectedPersonaId} onClick={() => { useAppStore.getState().setSelectedPersona(agent.id); setAttachOpen(false); }} className={`flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-left ${menuItemClass(agent.id === selectedPersonaId)}`}>
                      <span className="truncate">{agent.name || agent.id}</span>
                      {agent.id === selectedPersonaId && <Check className="h-3.5 w-3.5 text-[var(--accent)]" />}
                    </button>
                  ))}
                </ComposerPopover>
              ) : (
                <button type="button" disabled={attachDisabled} onClick={() => fileInputRef.current?.click()} title="Attach files" aria-label="Attach files" className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-40"><Plus className="h-4 w-4" /></button>
              )}
              <button
                type="button"
                data-spatial-control=""
                aria-pressed={spatialArmed}
                aria-label="Point or link workspace elements"
                title={spatialArmed ? "Exit Point/Link mode (Esc)" : "Point or Link anything in workspace (Alt+Click or Alt+Drag)"}
                onClick={() => useAppStore.getState().setSpatialArmed(!spatialArmed)}
                className={`inline-flex h-7 shrink-0 items-center gap-1 rounded-md px-2 text-xs font-medium transition ${
                  spatialArmed
                    ? "bg-cyan-500/20 text-cyan-300 ring-1 ring-cyan-400/60"
                    : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                }`}
              >
                <Crosshair className="h-3.5 w-3.5" />
                <span className="hidden sm:inline">{spatialArmed ? "Pointing" : "Point"}</span>
              </button>

              <ModelPicker
                variant="pill"
                side="top"
                allowAuto
                models={readyModels}
                value={selectedModel}
                defaultModelId={models.default || models.default_model}
                onSelect={(id) => useAppStore.getState().setSessionModel(id)}
                footer={
                  <button
                    type="button"
                    onClick={() => useAppStore.getState().setActiveView("settings")}
                    className="flex w-full items-center justify-between rounded-md px-2 py-1 text-xs text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                  >
                    <span className="inline-flex items-center gap-1.5"><Settings2 className="h-3 w-3" /> Model settings</span>
                    <span>→</span>
                  </button>
                }
              />

              {reasoningEfforts.length > 0 && (
                <ComposerPopover
                  open={effortOpen}
                  onOpenChange={setEffortOpen}
                  align="start"
                  contentClassName="w-56 p-1.5 text-[13px]"
                  trigger={
                    <button
                      type="button"
                      title={`Reasoning effort: ${activeEffortLabel}`}
                      aria-label={`Reasoning effort: ${activeEffortLabel}`}
                      className={`inline-flex shrink-0 ${PILL_TRIGGER_CLS} ${activeEffort ? "text-[var(--text-secondary)]" : ""}`}
                    >
                      <Brain className="h-3 w-3 shrink-0" />
                      <span>{activeEffort ? activeEffortLabel : "Effort"}</span>
                      <ChevronDown className="h-3 w-3 shrink-0 opacity-65" />
                    </button>
                  }
                >
                  <p className="px-2.5 pt-1 pb-1 text-xs text-[var(--text-muted)]">Reasoning effort</p>
                  <button
                    type="button"
                    aria-pressed={activeEffort === null}
                    onClick={() => {
                      setEffortOpen(false);
                      void useAppStore.getState().setSessionReasoningEffort(null);
                    }}
                    className={`flex w-full items-start gap-2 rounded-md px-2.5 py-1.5 text-left transition ${menuItemClass(activeEffort === null)}`}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="font-medium text-[var(--text)]">Default</div>
                      <div className="mt-0.5 text-xs leading-snug text-[var(--text-muted)]">Model default reasoning</div>
                    </div>
                    {activeEffort === null && <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />}
                  </button>
                  {reasoningEfforts.map((effort) => {
                    const active = activeEffort === effort;
                    const meta = EFFORT_META[effort];
                    return (
                      <button
                        key={effort}
                        type="button"
                        aria-pressed={active}
                        onClick={() => {
                          setEffortOpen(false);
                          void useAppStore.getState().setSessionReasoningEffort(effort);
                        }}
                        className={`flex w-full items-start gap-2 rounded-md px-2.5 py-1.5 text-left transition ${menuItemClass(active)}`}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="font-medium text-[var(--text)]">{effortLabel(effort)}</div>
                          {meta && <div className="mt-0.5 text-xs leading-snug text-[var(--text-muted)]">{meta.desc}</div>}
                        </div>
                        {active && <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />}
                      </button>
                    );
                  })}
                </ComposerPopover>
              )}
            </div>

            <div className="ml-auto flex shrink-0 items-center gap-1">
              <ComposerPopover open={executionOpen} onOpenChange={setExecutionOpen} align="end"
                contentClassName="w-64 p-1.5 text-[13px]"
                trigger={<button type="button" aria-label={`Execution mode: ${executionMode}`}
                  className={`inline-flex capitalize ${PILL_TRIGGER_CLS}`}>
                  {executionMode}<ChevronDown className="h-3 w-3 opacity-65" />
                </button>}>
                {([["auto", "Choose a budget based on the task."],
                  ["standard", "Up to 30 active minutes and 128 calls."],
                  ["persistent", "Use the full configured task budget."]] as const).map(([mode, hint]) =>
                  <button key={mode} type="button" aria-pressed={mode === executionMode}
                    onClick={() => { useAppStore.setState({executionMode: mode}); setExecutionOpen(false); }}
                    className="block w-full rounded-md p-2 text-left hover:bg-[var(--surface-hover)]">
                    <span className="flex justify-between capitalize">{mode}{mode === executionMode && <Check className="h-4 w-4" />}</span>
                    <span className="text-xs text-[var(--text-muted)]">{hint}</span>
                  </button>)}
              </ComposerPopover>
              <button
                type="button"
                aria-pressed={harnessMode === "freehand"}
                title={harnessMode === "freehand" ? "Freehand mode ON (5 compact primitives + kg CLI, lowest token overhead)" : "Auto harness active (Lean for frontier models, Guided for fast/local) — click for Freehand"}
                onClick={() => useAppStore.getState().setHarnessMode(harnessMode === "freehand" ? "auto" : "freehand")}
                className={`inline-flex ${PILL_TRIGGER_CLS} ${harnessMode === "freehand" ? "bg-[var(--accent-soft)] text-[var(--accent)]" : ""}`}
              >
                <span>Freehand</span>
              </button>
              <ComposerPopover
                open={permOpen}
                onOpenChange={(open) => { setPermOpen(open); if (!open) setConfirmFull(false); }}
                align="end"
                contentClassName="w-64 p-1.5 text-[13px]"
                trigger={
                  <button type="button" title="Autonomy mode" aria-label={`Autonomy mode: ${currentAutonomy}`} className={`inline-flex ${PILL_TRIGGER_CLS}`}>
                    <Shield className="h-3 w-3 shrink-0" />
                    <span>{currentAutonomy}</span>
                    <ChevronDown className="h-3 w-3 shrink-0 opacity-65" />
                  </button>
                }
              >
                {confirmFull ? (
                  <div className="space-y-2.5 p-2">
                    <div className="font-medium text-[var(--text)]">Enable Full autonomy?</div>
                    <p className="text-xs leading-snug text-[var(--text-muted)]">Kageha will run actions in this thread without pausing for confirmation.</p>
                    <div className="flex items-center justify-end gap-1.5">
                      <button type="button" onClick={() => setConfirmFull(false)} className="rounded-md px-2.5 py-1 text-xs text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]">Cancel</button>
                      <button type="button" onClick={() => void saveAutonomy("full", true)} className="rounded-md bg-[var(--accent)] px-2.5 py-1 text-xs font-medium text-[var(--bg)] hover:bg-[var(--accent-strong)]">Enable Full</button>
                    </div>
                  </div>
                ) : (
                  AUTONOMY_MODES.map((m) => {
                    const label = activeSessionId && m.id === "auto" ? "Routine review" : m.label;
                    const active = currentAutonomy === label;
                    const isDisabled = Boolean(activeSessionId && m.id === "auto" && !permissions?.reviewer_available);
                    return (
                      <button
                        key={m.id} type="button" disabled={isDisabled} title={isDisabled ? "Requires a configured reviewer model" : undefined}
                        onClick={() => (m.id === "full" ? setConfirmFull(true) : void saveAutonomy(m.id, false))}
                        className={`flex w-full items-start gap-2 rounded-md px-2.5 py-2 text-left transition disabled:cursor-not-allowed disabled:opacity-40 ${
                          active ? "bg-[var(--surface-active)] text-[var(--text)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
                        }`}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="font-medium text-[var(--text)]">{label}</div>
                          <div className="mt-0.5 text-xs leading-snug text-[var(--text-muted)]">{isDisabled ? "Requires a configured reviewer model" : m.desc}</div>
                        </div>
                        {active && <Check className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />}
                      </button>
                    );
                  })
                )}
              </ComposerPopover>

              <LiveFooterControls live={live} />
              {((!showStopButton && !live.active) || hasDraft) && (
                <button type="button" disabled={!canSend || !hasDraft} onClick={() => void submit()} title={sendLabel} aria-label={sendLabel} className="flex h-8 min-w-8 items-center justify-center gap-1 rounded-full bg-[var(--accent)] px-2 text-[13px] font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)] disabled:bg-[var(--surface-active)] disabled:text-[var(--text-muted)]">
                  {isStreaming && !waitingForInput && !live.canSendText ? "Send" : <ArrowUp className="size-4" />}
                </button>
              )}
              {showStopButton && (
                <button type="button" onClick={() => void useAppStore.getState().cancelTurn()} title="Stop generation" aria-label="Stop generation" className="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
                  <Square className="h-3 w-3 fill-current" />
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

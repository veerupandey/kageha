import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import * as Popover from "@radix-ui/react-popover";
import {
  ArrowUp, Brain, Check, ChevronDown, FileText, Loader2,
  Plus, Settings2, Shield, Square, X,
} from "lucide-react";
import { api, ApiError, makeClientRequestId } from "../../lib/api";
import { isComposerAttemptPersisted } from "../../lib/composerDraftStorage";
import type { SessionFileEntry } from "../../lib/types";
import { EMPTY_COMPOSER_DRAFT, getAuthGeneration, useAppStore } from "../../store/appStore";
import { ModelPicker } from "../shared/ModelPicker";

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
        <Popover.Content side="top" align={align} sideOffset={8} className={`z-50 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] shadow-2xl ${contentClassName}`}>
          {children}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

export function Composer() {
  const activeSessionId = useAppStore((s) => s.activeSessionId);
  const isStreaming = useAppStore((s) => (s.activeSessionId ? s.runsById[s.activeSessionId]?.status === "streaming" : false));
  const pendingApproval = useAppStore((s) => (s.activeSessionId ? s.runsById[s.activeSessionId]?.pendingApproval ?? null : null));
  const pendingApprovals = useAppStore((s) => (s.activeSessionId ? s.runsById[s.activeSessionId]?.pendingApprovals : undefined));
  const slashCommands = useAppStore((s) => s.slashCatalog.commands ?? []);
  const models = useAppStore((s) => s.models);
  const permissions = useAppStore((s) => s.permissions);
  const agents = useAppStore((s) => s.agents);
  const selectedModel = useAppStore((s) => s.selectedModel);
  const selectedReasoningEffort = useAppStore((s) => s.selectedReasoningEffort);
  const selectedPersonaId = useAppStore((s) => s.selectedPersonaId);
  const draft = useAppStore((s) => s.composerDrafts[s.activeSessionId ?? ""] ?? EMPTY_COMPOSER_DRAFT);
  const updateDraft = useAppStore((s) => s.updateComposerDraft);
  const draftStorageAvailable = useAppStore((s) => s.draftStorageAvailable);
  const allowSendWithoutStorage = useAppStore((s) => s.allowSendWithoutStorage);
  const { text, attachments, submitting } = draft;
  const uploading = draft.uploads > 0;

  const setText = (value: string | ((prev: string) => string)) =>
    updateDraft(useAppStore.getState().activeSessionId, (cur) => ({ ...cur, text: typeof value === "string" ? value : value(cur.text), sendError: "", requestId: undefined }));

  const [permOpen, setPermOpen] = useState(false);
  const [effortOpen, setEffortOpen] = useState(false);
  const [confirmFull, setConfirmFull] = useState(false);
  const [attachOpen, setAttachOpen] = useState(false);
  const [confirmUnlockFor, setConfirmUnlockFor] = useState<string | null>(null);
  const [mentionFiles, setMentionFiles] = useState<SessionFileEntry[]>([]);
  const [menuIndex, setMenuIndex] = useState(0);

  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const allApprovals = useMemo(
    () => pendingApprovals ?? (pendingApproval ? [pendingApproval] : []),
    [pendingApprovals, pendingApproval],
  );
  const pendingBlockingQuestion = allApprovals.find((a) => a.action === "ask_human" && a.nonblocking !== true) ?? null;
  const waitingForPermission = allApprovals.some((a) => a.action !== "ask_human" && a.nonblocking !== true);
  const waitingForInput = Boolean(pendingBlockingQuestion) && !waitingForPermission;
  const canSend = !draft.deleting && !draft.attempt && !draft.attachmentsOmitted && !submitting && !uploading && !waitingForPermission && (!isStreaming || waitingForInput || !attachments.length);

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
    if (source.attempt || source.deleting || source.submitting || (!sid0 && source.uploads)) return;
    const list = Array.from(files).slice(0, Math.max(0, 8 - source.attachments.length - source.uploads));
    if (list.length < files.length) useAppStore.getState().pushToast({ title: "A message can have up to eight attachments", tone: "warning" });
    if (!list.length) return;
    updateDraft(sid0, (cur) => ({ ...cur, uploads: cur.uploads + list.length }));
    const draftOwner = useAppStore.getState().composerDrafts[sid0 ?? ""]?.owner;
    const updateUploadOwner = (update: Parameters<typeof updateDraft>[1]) => {
      if (getAuthGeneration() !== authGen) return;
      const entry = Object.entries(useAppStore.getState().composerDrafts).find(([, d]) => d.owner === draftOwner);
      if (entry) updateDraft(entry[0] || null, update);
    };
    try {
      const owner = sid0 ?? (await ensureSession());
      if (!owner || getAuthGeneration() !== authGen) return;
      const results = await Promise.allSettled(list.map((file) => api.uploadFile(owner, file)));
      if (getAuthGeneration() !== authGen) return;
      const uploaded = results.flatMap((r) => (r.status === "fulfilled" ? [r.value] : []));
      updateUploadOwner((cur) => ({ ...cur, attachments: [...cur.attachments, ...uploaded], requestId: undefined }));
      const failure = results.find((r) => r.status === "rejected");
      if (failure) throw failure.reason;
    } catch (err) {
      if (getAuthGeneration() === authGen) {
        useAppStore.getState().pushToast({ title: "Upload failed", body: err instanceof Error ? err.message : "Could not upload file", tone: "error" });
      }
    } finally {
      updateUploadOwner((cur) => ({ ...cur, uploads: Math.max(0, cur.uploads - list.length) }));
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
    const runNow = sid0 ? store.runsById[sid0] : undefined;
    const isStreamingNow = runNow?.status === "streaming";
    const approvalsNow = runNow?.pendingApprovals ?? (runNow?.pendingApproval ? [runNow.pendingApproval] : []);
    const pendingQuestionNow = approvalsNow.find((a) => a.action === "ask_human" && a.nonblocking !== true) ?? null;
    const waitingPermissionNow = approvalsNow.some((a) => a.action !== "ask_human" && a.nonblocking !== true);
    const waitingInputNow = Boolean(pendingQuestionNow) && !waitingPermissionNow;
    const trimmed = original.text.trim();
    if (
      original.deleting || original.attempt || original.attachmentsOmitted || original.submitting || original.uploads
      || waitingPermissionNow || (isStreamingNow && !waitingInputNow && original.attachments.length > 0)
      || (!trimmed && !original.attachments.length)
    ) return;
    if (trimmed === "/browser") { store.openStageTab("browser"); setText(""); return; }
    const attachmentNote = original.attachments.map((a) => a.path || a.name || a.filename).filter(Boolean).map((p) => `- \`${p}\``).join("\n");
    const replyText = [trimmed, attachmentNote ? `Attached files:\n${attachmentNote}` : ""].filter(Boolean).join("\n\n");
    // Match Rust str::trim Unicode White_Space bounds for direct question replies.
    const backendReply = replyText.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
    if (waitingInputNow && (!backendReply || new TextEncoder().encode(backendReply).length > 4096)) {
      store.pushToast({ title: "Could not send answer", body: "Answers must contain 1 to 4,096 UTF-8 bytes, including attached file references.", tone: "error" });
      return;
    }
    const mode = trimmed.match(/^\/(plan|goal)\b/i)?.[1].toLowerCase() ?? null;
    const requestId = original.requestId ?? makeClientRequestId();
    updateDraft(sid0, (cur) => ({ ...cur, submitting: true, operation: requestId, requestId }));
    const owner = useAppStore.getState().composerDrafts[sid0 ?? ""]?.owner;
    const updateOwned = (update: Parameters<typeof updateDraft>[1]) => {
      if (getAuthGeneration() !== authGen) return;
      const entry = Object.entries(useAppStore.getState().composerDrafts).find(([, d]) => d.owner === owner);
      if (entry) updateDraft(entry[0] || null, (d) => (d.operation === requestId ? update(d) : d));
    };
    try {
      const sid = sid0 ?? (await ensureSession());
      if (!sid || getAuthGeneration() !== authGen) return;
      let accepted: boolean;
      if (isStreamingNow && !waitingInputNow && (useAppStore.getState().activeSessionId !== sid || original.attachments.length)) return;
      if (waitingInputNow || isStreamingNow) {
        const attempt = { id: requestId, textRevision: original.revision, kind: waitingInputNow ? "answer" as const : "steer" as const };
        updateOwned((d) => ({ ...d, attempt, sendError: "" }));
        if (!isComposerAttemptPersisted(sid, attempt) && !useAppStore.getState().allowSendWithoutStorage) {
          updateOwned((d) => (d.attempt === attempt ? { ...d, attempt: undefined } : d));
          useAppStore.setState({ draftStorageAvailable: false });
          throw new Error("Draft recovery storage is unavailable. Copy your text and use fallback send if you want to send anyway.");
        }
      }
      if (waitingInputNow && pendingQuestionNow) {
        try {
          await store.answerQuestion(sid, pendingQuestionNow.approval_id, { custom_answer: replyText });
        } catch (err) {
          if (getAuthGeneration() !== authGen) return;
          if (err instanceof ApiError && (err.status === 400 || err.status === 404)) {
            updateOwned((d) => ({ ...d, attempt: undefined, requestId: undefined, sendError: err.message }));
          }
          throw err;
        }
        if (getAuthGeneration() !== authGen) return;
        accepted = true;
      } else if (isStreamingNow) {
        try {
          await store.steerMessage(original.text);
        } catch (err) {
          if (getAuthGeneration() !== authGen) return;
          if (err instanceof ApiError && (err.status === 400 || err.status === 409)) {
            updateOwned((d) => ({ ...d, attempt: undefined, requestId: undefined, sendError: err.message }));
          }
          throw err;
        }
        if (getAuthGeneration() !== authGen) return;
        accepted = true;
      } else {
        accepted = await store.sendMessage(original.text, {
          attachments: original.attachments, mode, sessionId: sid, clientRequestId: requestId, textRevision: original.revision,
        });
        if (getAuthGeneration() !== authGen) return;
      }
      if (accepted && (waitingInputNow || isStreamingNow || !useAppStore.getState().composerDrafts[sid]?.attempt)) {
        updateOwned((cur) => ({
          ...cur,
          text: cur.revision === original.revision ? "" : cur.text,
          attachments: cur.attachments.filter((att) => !original.attachments.includes(att)),
          requestId: undefined,
          attempt: undefined,
          attachmentsOmitted: false,
          sendError: "",
        }));
      }
    } catch (err) {
      if (getAuthGeneration() === authGen) {
        store.pushToast({ title: isStreamingNow ? "Could not steer turn" : "Could not send message", body: err instanceof Error ? err.message : "Unknown error", tone: "error" });
      }
    } finally {
      if (getAuthGeneration() === authGen) {
        updateOwned((cur) => ({ ...cur, submitting: false, operation: undefined }));
      }
    }
  };

  const showStopButton = isStreaming || waitingForPermission || waitingForInput;
  const hasDraft = Boolean(text.trim() || attachments.length);

  return (
    <div className="relative shrink-0 bg-gradient-to-t from-[var(--bg)] via-[var(--bg)]/95 to-transparent px-4 pt-1 pb-3.5">
      <div className="mx-auto w-full max-w-[740px]">
        <div
          onDragOver={(e) => e.preventDefault()}
          onDrop={(e) => { e.preventDefault(); if (e.dataTransfer.files?.length) void uploadFiles(e.dataTransfer.files); }}
          className="relative rounded-xl border border-[var(--border)] bg-[var(--surface)] transition focus-within:border-[var(--accent-ring)]"
        >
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

          {(attachments.length > 0 || uploading) && (
            <div className="flex flex-wrap gap-1.5 px-3.5 pt-2.5">
              {attachments.map((att, i) => (
                <span key={`${att.id || att.name || i}`} className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-xs text-[var(--text-secondary)]">
                  <FileText className="h-3 w-3 text-[var(--accent)]" />
                  <span className="max-w-[180px] truncate">{att.filename || att.name || "file"}</span>
                  <button
                    type="button"
                    disabled={Boolean(draft.attempt) || submitting}
                    aria-label={`Remove ${att.filename || att.name || "attachment"}`}
                    onClick={() => updateDraft(useAppStore.getState().activeSessionId, (cur) => ({ ...cur, attachments: cur.attachments.filter((_, idx) => idx !== i), requestId: undefined }))}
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

          {draft.attempt && (
            <div role="alert" className="space-y-1.5 px-3.5 pt-2.5 text-xs text-[var(--text-secondary)]">
              <p>
                {draft.attempt.kind === "turn"
                  ? "Submission outcome is uncertain and may have been received. Check the thread before sending again."
                  : "Answer or steer status is uncertain and may have been received. Check the thread before sending again."}
              </p>
              <p className="text-[var(--text-muted)]">
                Reference: {activeSessionId ? `${activeSessionId}/${draft.attempt.id}` : draft.attempt.id}
              </p>
              <div className="flex flex-wrap items-center gap-3">
                {confirmUnlockFor === draft.attempt.id ? (
                  <span className="inline-flex flex-wrap items-center gap-2">
                    <span className="text-[var(--warning)]">Only unlock after checking the thread; resending can repeat side effects.</span>
                    <button
                      type="button"
                      className="underline text-[var(--text)]"
                      onClick={() => {
                        const sid = useAppStore.getState().activeSessionId;
                        useAppStore.getState().unlockComposerAttempt(sid ?? "");
                        setConfirmUnlockFor(null);
                      }}
                    >
                      Confirm unlock
                    </button>
                    <button type="button" className="underline" onClick={() => setConfirmUnlockFor(null)}>Cancel</button>
                  </span>
                ) : (
                  <button type="button" className="underline" onClick={() => setConfirmUnlockFor(draft.attempt?.id ?? null)}>
                    Unlock draft
                  </button>
                )}
              </div>
            </div>
          )}
          {draft.textOmitted && (
            <p role="alert" className="px-3.5 pt-2 text-xs text-[var(--warning)]">
              Storage limits omitted saved draft text for this submission reference. Keep a separate copy while checking the thread.
            </p>
          )}
          {draft.attachmentsOmitted && (
            <p role="status" className="px-3.5 pt-2 text-xs text-[var(--text-muted)]">
              Draft text recovered; previous file attachments were omitted.{" "}
              <button type="button" className="underline text-[var(--text)]" onClick={() => updateDraft(useAppStore.getState().activeSessionId, (cur) => ({ ...cur, attachmentsOmitted: false }))}>
                Continue without previous files
              </button>
            </p>
          )}
          {!draftStorageAvailable && !allowSendWithoutStorage && (
            <p role="status" className="px-3.5 pt-2 text-xs text-[var(--warning)]">
              Browser draft storage is unavailable; safe sending is paused.{" "}
              <button type="button" className="underline text-[var(--text)]" onClick={() => useAppStore.getState().enableSendWithoutStorage()}>
                Send without reload recovery
              </button>
            </p>
          )}
          {draft.sendError && !draft.attempt && (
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
                : isStreaming ? "Steer the agent…"
                : "Ask anything… (@ files, / commands)"
            }
            className="w-full resize-none bg-transparent px-3.5 pt-3 pb-2 text-sm leading-[1.55] text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none"
          />

          <div className="flex items-center justify-between gap-2 px-2.5 pb-2">
            <div className="flex min-w-0 items-center gap-1">
              <input ref={fileInputRef} type="file" multiple className="hidden" onChange={(e) => { if (e.target.files) void uploadFiles(e.target.files); e.target.value = ""; }} />
              {agents.length > 1 ? (
                <ComposerPopover open={attachOpen} onOpenChange={setAttachOpen} contentClassName="w-56 p-1.5 text-[13px]"
                  trigger={<button type="button" aria-label="Add files or persona" className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"><Plus className="h-4 w-4" /></button>}
                >
                  <button type="button" disabled={Boolean(draft.attempt) || draft.deleting || uploading || submitting || attachments.length >= 8} onClick={() => { setAttachOpen(false); fileInputRef.current?.click(); }} className="w-full rounded-md px-2.5 py-1.5 text-left hover:bg-[var(--surface-hover)] disabled:opacity-40">Attach files</button>
                  <p className="px-2.5 pt-2 pb-1 text-xs text-[var(--text-muted)]">Persona</p>
                  {agents.map((agent) => (
                    <button key={agent.id} type="button" aria-pressed={agent.id === selectedPersonaId} onClick={() => { useAppStore.getState().setSelectedPersona(agent.id); setAttachOpen(false); }} className={`flex w-full items-center justify-between rounded-md px-2.5 py-1.5 text-left ${menuItemClass(agent.id === selectedPersonaId)}`}>
                      <span className="truncate">{agent.name || agent.id}</span>
                      {agent.id === selectedPersonaId && <Check className="h-3.5 w-3.5 text-[var(--accent)]" />}
                    </button>
                  ))}
                </ComposerPopover>
              ) : (
                <button type="button" disabled={Boolean(draft.attempt) || draft.deleting || uploading || submitting || attachments.length >= 8} onClick={() => fileInputRef.current?.click()} title="Attach files" aria-label="Attach files" className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-40"><Plus className="h-4 w-4" /></button>
              )}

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

            <div className="flex shrink-0 items-center gap-1">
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

              {(!showStopButton || hasDraft) && (
                <button type="button" disabled={!canSend || !hasDraft} onClick={() => void submit()} title={waitingForInput ? "Send answer" : isStreaming ? "Send steer" : "Send message"} aria-label={waitingForInput ? "Send answer" : isStreaming ? "Send steer" : "Send message"} className="flex h-7 items-center justify-center gap-1 rounded-md bg-[var(--accent)] px-2 text-[13px] font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)] disabled:bg-[var(--surface-active)] disabled:text-[var(--text-muted)]">
                  {isStreaming && !waitingForInput ? "Send" : <ArrowUp className="h-3.5 w-3.5" />}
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

import { useCallback, useEffect, useState } from "react";
import type { KeyboardEvent } from "react";
import { Archive, RefreshCw, Sparkles } from "lucide-react";
import { api } from "../../lib/api";
import { useAppStore } from "../../store/appStore";
import { Button, ConfirmButton, ErrorBanner, ICON_BTN_CLS } from "./viewPrimitives";

const DEFAULT_MAX_BYTES = 4096;
const utf8Bytes = (text: string) => new TextEncoder().encode(text.trim()).length;
const formatByteCount = (bytes: number) => (bytes < 1024 ? `${bytes} B` : `${(bytes / 1024).toFixed(1)} KB`);

export interface ContinuityMemoryState {
  loading: boolean;
  consolidating: boolean;
  savingScope: "global" | "session" | null;
  error: string | null;
  maxBytes: number;
  savedGlobal: string;
  draftGlobal: string;
  savedSession: string;
  draftSession: string;
  archives: string[];
  setDraftGlobal: (value: string) => void;
  setDraftSession: (value: string) => void;
  reload: () => Promise<void>;
  save: (scope: "global" | "session", content?: string) => Promise<void>;
  consolidate: () => Promise<void>;
}

export function useContinuityMemory(chatId: string | null, active: boolean): ContinuityMemoryState {
  const pushToast = useAppStore((s) => s.pushToast);
  const [loading, setLoading] = useState(false);
  const [consolidating, setConsolidating] = useState(false);
  const [savingScope, setSavingScope] = useState<"global" | "session" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [maxBytes, setMaxBytes] = useState(DEFAULT_MAX_BYTES);
  const [savedGlobal, setSavedGlobal] = useState("");
  const [draftGlobal, setDraftGlobal] = useState("");
  const [savedSession, setSavedSession] = useState("");
  const [draftSession, setDraftSession] = useState("");
  const [archives, setArchives] = useState<string[]>([]);

  const applyPayload = useCallback((res: { global_memory?: string; session_memory?: string; archives?: string[]; max_bytes?: number }) => {
    const g = res.global_memory ?? "";
    const s = res.session_memory ?? "";
    setSavedGlobal(g);
    setDraftGlobal(g);
    setSavedSession(s);
    setDraftSession(s);
    setArchives(Array.isArray(res.archives) ? res.archives : []);
    if (typeof res.max_bytes === "number" && res.max_bytes > 0) setMaxBytes(res.max_bytes);
  }, []);

  const reload = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      applyPayload(await api.getContinuityMemory(chatId));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load memory");
    } finally {
      setLoading(false);
    }
  }, [chatId, applyPayload]);

  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    void api.getContinuityMemory(chatId)
      .then((res) => { if (!cancelled) applyPayload(res); })
      .catch((err) => { if (!cancelled) setError(err instanceof Error ? err.message : "Failed to load memory"); });
    return () => { cancelled = true; };
  }, [active, chatId, applyPayload]);

  const save = useCallback(async (scope: "global" | "session", override?: string) => {
    const content = override !== undefined ? override : scope === "global" ? draftGlobal : draftSession;
    setSavingScope(scope);
    setError(null);
    try {
      applyPayload(await api.saveContinuityMemory({ scope, chat_id: chatId, content }));
      pushToast({
        title: content.trim() ? (scope === "global" ? "Global memory saved" : "Thread memory saved") : "Memory cleared",
        tone: "success",
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save memory");
    } finally {
      setSavingScope(null);
    }
  }, [chatId, draftGlobal, draftSession, applyPayload, pushToast]);

  const consolidate = useCallback(async () => {
    setConsolidating(true);
    setError(null);
    try {
      const res = await api.consolidateContinuityMemory(chatId);
      if (res.busy) {
        pushToast({ title: "Consolidation already running", tone: "info" });
      } else {
        const count = Array.isArray(res.consolidated) ? res.consolidated.length : 0;
        pushToast({
          title: "Memory consolidated",
          body: count > 0 ? `Updated from ${count} thread${count === 1 ? "" : "s"}` : "Already up to date",
          tone: "success",
        });
      }
      applyPayload(await api.getContinuityMemory(chatId));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to consolidate memory");
    } finally {
      setConsolidating(false);
    }
  }, [chatId, applyPayload, pushToast]);

  return {
    loading, consolidating, savingScope, error, maxBytes,
    savedGlobal, draftGlobal, savedSession, draftSession, archives,
    setDraftGlobal, setDraftSession, reload, save, consolidate,
  };
}

export function MemoryTabActions({ memory }: { memory: ContinuityMemoryState }) {
  return (
    <div className="flex items-center gap-1.5">
      <button
        type="button"
        onClick={() => void memory.reload()}
        disabled={memory.loading || memory.consolidating}
        title="Refresh memory"
        aria-label="Refresh memory"
        className={ICON_BTN_CLS}
      >
        <RefreshCw className={`h-3.5 w-3.5 ${memory.loading ? "animate-spin" : ""}`} />
      </button>
      <button
        type="button"
        onClick={() => void memory.consolidate()}
        disabled={memory.consolidating || memory.savingScope !== null}
        className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1.5 text-control font-medium text-[var(--text)] transition hover:bg-[var(--surface-hover)] disabled:opacity-50"
      >
        <Sparkles className={`h-3.5 w-3.5 text-[var(--accent)] ${memory.consolidating ? "animate-pulse" : ""}`} />
        {memory.consolidating ? "Consolidating…" : "Consolidate"}
      </button>
    </div>
  );
}

function MemoryCard({
  title, subtitle, badge, value, savedValue, maxBytes, placeholder, rows, saving, onChange, onSave, onClear,
}: {
  title: string;
  subtitle: string;
  badge?: string | null;
  value: string;
  savedValue: string;
  maxBytes: number;
  placeholder: string;
  rows: number;
  saving: boolean;
  onChange: (value: string) => void;
  onSave: () => void;
  onClear: () => void;
}) {
  const [confirmClear, setConfirmClear] = useState(false);
  const dirty = value.trim() !== savedValue.trim();
  const bytes = utf8Bytes(value);
  const overBudget = bytes > maxBytes;
  const hasSaved = savedValue.trim().length > 0;

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s" && dirty && !saving) {
      e.preventDefault();
      onSave();
    }
  };

  return (
    <section className="rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-4">
      <div className="mb-2.5 flex items-start justify-between gap-3">
        <div className="min-w-0">
          <h3 className="text-control font-semibold text-[var(--text)]">{title}</h3>
          <p className="truncate text-meta text-[var(--text-muted)]">{subtitle}</p>
        </div>
        {badge && (
          <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-meta text-[var(--text-muted)]">
            <Archive className="h-3 w-3" />
            {badge}
          </span>
        )}
      </div>

      <textarea
        rows={rows}
        value={value}
        aria-label={title}
        placeholder={placeholder}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={handleKeyDown}
        className="w-full resize-y rounded-lg border border-[var(--border-strong)] bg-[var(--surface)] px-3 py-2.5 font-mono text-control leading-relaxed text-[var(--text)] placeholder:font-sans placeholder:text-[var(--text-muted)] focus:border-[var(--accent)] focus:outline-none"
      />

      <div className="mt-2.5 flex items-center justify-between gap-2">
        <span className={`text-meta tabular-nums ${overBudget ? "text-[var(--danger)]" : "text-[var(--text-muted)]"}`}>
          {formatByteCount(bytes)} / {formatByteCount(maxBytes)}
          {overBudget ? " · trimmed on save" : ""}
        </span>
        <div className="flex items-center gap-1.5">
          {hasSaved && (
            <ConfirmButton
              active={confirmClear}
              disabled={saving}
              label="Clear"
              confirmLabel="Clear memory"
              onStart={() => setConfirmClear(true)}
              onCancel={() => setConfirmClear(false)}
              onConfirm={() => {
                setConfirmClear(false);
                onClear();
              }}
            />
          )}
          <Button
            variant={dirty ? "primary" : "quiet"}
            disabled={!dirty || saving}
            onClick={onSave}
          >
            {saving ? "Saving…" : "Save"}
          </Button>
        </div>
      </div>
    </section>
  );
}

export function MemoryTab({
  memory, activeSessionId, activeSessionTitle,
}: {
  memory: ContinuityMemoryState;
  activeSessionId: string | null;
  activeSessionTitle?: string | null;
}) {
  const archiveLabel = memory.archives.length > 0
    ? `${memory.archives.length} archived snapshot${memory.archives.length === 1 ? "" : "s"}`
    : null;

  return (
    <div className="space-y-4">
      <p className="text-body text-[var(--text-secondary)]">
        Always loaded at turn start. Kageha distills durable context automatically after idle threads; edit or clear any note anytime.
      </p>

      <ErrorBanner message={memory.error} />

      {memory.loading && !memory.savedGlobal && !memory.savedSession ? (
        <div className="py-10 text-center text-control text-[var(--text-muted)]">Loading memory…</div>
      ) : (
        <>
          <MemoryCard
            title="Global Memory"
            subtitle="Applies across every new thread · secrets are redacted automatically"
            value={memory.draftGlobal}
            savedValue={memory.savedGlobal}
            maxBytes={memory.maxBytes}
            placeholder="Nothing saved yet — Kageha distills your durable preferences, projects, and goals automatically after idle threads."
            rows={6}
            saving={memory.savingScope === "global"}
            onChange={memory.setDraftGlobal}
            onSave={() => void memory.save("global")}
            onClear={() => void memory.save("global", "")}
          />

          {activeSessionId && (
            <MemoryCard
              title="This Thread"
              subtitle={activeSessionTitle ? `Working notes for “${activeSessionTitle}”` : "Working notes for the active thread"}
              badge={archiveLabel}
              value={memory.draftSession}
              savedValue={memory.savedSession}
              maxBytes={memory.maxBytes}
              placeholder="No thread notes yet — Kageha records working context here as this thread progresses."
              rows={5}
              saving={memory.savingScope === "session"}
              onChange={memory.setDraftSession}
              onSave={() => void memory.save("session")}
              onClear={() => void memory.save("session", "")}
            />
          )}
        </>
      )}
    </div>
  );
}

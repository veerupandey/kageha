import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  AlertTriangle, BarChart3, Check, CheckCircle2, Clock, Code2, Copy,
  FileText, Globe, Link2, List, Star, Table2, User,
} from "lucide-react";
import { api } from "../../lib/api";
import type { CanvasCard } from "../../lib/types";
import { getAuthGeneration, useAppStore } from "../../store/appStore";

export const ASPECTS: Record<string, string> = {
  square: "aspect-square", wide: "aspect-[2/1]", tall: "aspect-[2/3]", "16:9": "aspect-video", "4:3": "aspect-[4/3]",
};

const TONES: Record<string, string> = {
  accent: "border-[var(--accent-ring)] bg-[var(--accent-soft)]",
  success: "border-[var(--success)]/30 bg-[var(--success-soft)]",
  warning: "border-[var(--warning)]/35 bg-[var(--warning-soft)]",
  danger: "border-[var(--danger)]/35 bg-[var(--danger-soft)]",
};

export const ACTION_BUTTON_STYLES: Record<string, string> = {
  primary: "border-[var(--accent-ring)] bg-[var(--accent-soft)] text-[var(--accent)]",
  danger: "border-[var(--danger)]/35 bg-[var(--danger-soft)] text-[var(--danger)]",
  default: "border-[var(--border-strong)] bg-[var(--surface)] text-[var(--text)]",
};

export const OVERLAY_BTN_CLS =
  "pointer-events-auto flex h-6 w-6 items-center justify-center rounded-md border border-[var(--border-strong)] bg-[var(--surface-elevated)]/90 text-[var(--text-secondary)] backdrop-blur-sm transition hover:text-[var(--text)] [@media(pointer:coarse)]:h-9 [@media(pointer:coarse)]:w-9";

export const sortBlocksByPriority = (blocks: CanvasCard[]) =>
  [...blocks].sort((a, b) => (b.priority ?? 0) - (a.priority ?? 0));

export const blockToneClass = (block: CanvasCard, fallback: string) =>
  TONES[block.tone ?? (typeof block.data?.tone === "string" ? block.data.tone : "")] ?? fallback;

const BLOCK_ICON_MAP = {
  chart: BarChart3, table: Table2, list: List, note: FileText, link: Link2,
  check: CheckCircle2, alert: AlertTriangle, clock: Clock, star: Star,
  user: User, globe: Globe, code: Code2,
} as const;

function BlockIcon({ name, className = "h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" }: { name?: string; className?: string }) {
  const Icon = name ? BLOCK_ICON_MAP[name as keyof typeof BLOCK_ICON_MAP] : undefined;
  return Icon ? <Icon className={className} aria-hidden="true" /> : null;
}

export function CanvasBlockHeader({ block, inline = false, leading, trailing }: { block: CanvasCard; inline?: boolean; leading?: ReactNode; trailing?: ReactNode }) {
  if (!block.title && !block.subtitle && !block.icon && !leading && !trailing) return null;
  const Heading = inline ? "h4" : "h3";
  const titleCls = inline
    ? `truncate font-semibold text-[var(--text)] ${block.emphasis === "hero" ? "text-[15px]" : "text-[13px]"}`
    : block.emphasis === "hero" ? "text-lg font-semibold" : "font-semibold";
  return (
    <header className="mb-2 flex items-start justify-between gap-2">
      <div className="flex min-w-0 flex-1 items-start gap-2">
        {leading}
        <BlockIcon name={block.icon} className="mt-0.5 h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />
        <div className="min-w-0 flex-1">
          {block.title && <Heading className={titleCls}>{block.title}</Heading>}
          {block.subtitle && (
            <p className={inline ? "truncate text-xs text-[var(--text-secondary)]" : "text-xs text-[var(--text-secondary)]"}>
              {block.subtitle}
            </p>
          )}
        </div>
      </div>
      {trailing}
    </header>
  );
}

export function useCopyState(timeoutMs = 1400) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  useEffect(() => () => { if (timerRef.current) window.clearTimeout(timerRef.current); }, []);
  const copy = (text: string) => {
    void navigator.clipboard?.writeText(text);
    setCopied(true);
    if (timerRef.current) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => setCopied(false), timeoutMs);
  };
  return { copied, copy };
}

export function CopyButton({
  text,
  label = "Copy",
  iconSize = 12,
  className = "inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]",
}: { text: string; label?: string; iconSize?: number; className?: string }) {
  const { copied, copy } = useCopyState();
  return (
    <button type="button" onClick={() => copy(text)} title={label} className={className}>
      {copied ? <Check size={iconSize} className="text-[var(--success)]" /> : <Copy size={iconSize} />}
      <span>{copied ? "Copied" : label}</span>
    </button>
  );
}

export type SurfaceActionHandler = (
  blockId: string,
  actionId: string,
  payload?: unknown,
) => Promise<{ ok: boolean; label?: string }>;

export function useCanvasAction({
  sessionId, blockId, version, turnId, onSurfaceAction, confirmMs = 2200, defaultConfirm = "Sent",
  failureMessage = "Canvas action failed.",
  notStartedMessage = "The action could not start a turn. Try again when the conversation is ready.",
}: {
  sessionId: string; blockId: string; version: number; turnId?: string;
  onSurfaceAction?: SurfaceActionHandler;
  confirmMs?: number; defaultConfirm?: string; failureMessage?: string; notStartedMessage?: string;
}) {
  const [busyId, setBusyId] = useState<string | null>(null);
  const [confirmed, setConfirmed] = useState<{ id: string; text: string } | null>(null);
  const [error, setError] = useState<string>();
  const timerRef = useRef<number | null>(null);
  useEffect(() => () => { if (timerRef.current) window.clearTimeout(timerRef.current); }, []);

  async function submit(actionId: string, payload?: unknown): Promise<boolean> {
    if (busyId || !actionId) return false;
    if (onSurfaceAction) {
      setBusyId(actionId);
      setError(undefined);
      try {
        const res = await onSurfaceAction(blockId, actionId, payload);
        if (res.ok) {
          setConfirmed({ id: actionId, text: res.label || defaultConfirm });
          if (timerRef.current) window.clearTimeout(timerRef.current);
          timerRef.current = window.setTimeout(() => setConfirmed(null), confirmMs);
        }
        return res.ok;
      } catch (reason) {
        setError(reason instanceof Error ? reason.message : failureMessage);
        return false;
      } finally {
        setBusyId(null);
      }
    }
    const authGen = getAuthGeneration();
    const state = useAppStore.getState();
    if (state.activeSessionId !== sessionId) return false;
    setBusyId(actionId);
    setError(undefined);
    try {
      const result = await api.postCanvasAction(sessionId, {
        blockId, actionId, version,
        ...(payload !== undefined ? { payload } : {}),
        ...(turnId ? { turnId } : {}),
      });
      if (getAuthGeneration() !== authGen) return false;
      if (result.message) {
        const started = await state.sendMessage(result.message, { sessionId });
        if (getAuthGeneration() !== authGen) return false;
        if (!started && useAppStore.getState().activeSessionId === sessionId) {
          setError(notStartedMessage);
          return false;
        }
      }
      setConfirmed({ id: actionId, text: result.queued ? "Queued" : defaultConfirm });
      if (timerRef.current) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => setConfirmed(null), confirmMs);
      return true;
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : failureMessage);
      return false;
    } finally {
      setBusyId(null);
    }
  }

  return { busyId, confirmed, error, clearConfirmed: () => setConfirmed(null), submit };
}

import { useEffect, useRef, useState, type ReactNode } from "react";
import DOMPurify from "dompurify";
import { Check, Copy, Download, ExternalLink, Loader2, Maximize2 } from "lucide-react";
import { loadHighlighter } from "../../lib/highlight";
import { downloadBlob, resolveSessionAssetUrl, sanitizeFilename } from "../../lib/sessionFiles";
import type { CanvasCard } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { Markdown } from "../chat/Markdown";
import { CanvasChart } from "./CanvasChart";
import { ACTION_BUTTON_STYLES, ASPECTS, CopyButton, OVERLAY_BTN_CLS, useCanvasAction, useCopyState, type SurfaceActionHandler } from "./canvasShared";
import { SandboxedWidgetFrame } from "./SandboxedWidgetFrame";

const asString = (v: unknown) => (typeof v === "string" ? v : "");
const asText = (v: unknown) => (typeof v === "number" || typeof v === "boolean" ? String(v) : asString(v));
const asRecords = (v: unknown): Record<string, unknown>[] =>
  Array.isArray(v) ? v.filter((i) => i && typeof i === "object" && !Array.isArray(i)) : [];

const CONTROL_INPUT_CLS =
  "min-h-[34px] w-full rounded-md border border-[var(--border-strong)] bg-[var(--bg-subtle)] px-2.5 py-1.5 text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]";
const IMG_OVERLAY_BTN_CLS =
  "flex h-7 w-7 items-center justify-center rounded-md bg-[var(--surface-elevated)]/90 text-[var(--text)] backdrop-blur-sm transition hover:bg-[var(--surface-hover)]";
const TREND_META: Record<string, { cls: string; prefix: string }> = {
  up: { cls: "text-[var(--success)]", prefix: "↑ " },
  down: { cls: "text-[var(--danger)]", prefix: "↓ " },
  flat: { cls: "text-[var(--text-secondary)]", prefix: "→ " },
};
const ALIGN_CLS: Record<string, string> = { right: "text-right", center: "text-center" };
function safeUrl(value: unknown, schemes: RegExp) {
  const url = asString(value).trim();
  return schemes.test(url) && !/\s/.test(url) && [...url].every((ch) => ch.charCodeAt(0) >= 32) ? url : undefined;
}

const imageSource = (value: unknown, sessionId: string) => {
  const src = asString(value).trim();
  return safeUrl(src, /^(https:\/\/|data:image\/)/i) ?? resolveSessionAssetUrl(src, sessionId) ?? undefined;
};

const normalizeFieldOptions = (raw: unknown): { value: string; label: string }[] =>
  Array.isArray(raw)
    ? raw.map((opt) =>
        typeof opt === "string"
          ? { value: opt, label: opt }
          : { value: asString((opt as Record<string, unknown>).value), label: asString((opt as Record<string, unknown>).label) },
      )
    : [];

function legacyMarkdown(data: Record<string, unknown>) {
  const escape = (value: unknown) => asText(value).replace(/[&\\`*_{}\[\]()<>#+.!|~:/-]/g, (ch) => `&#${ch.charCodeAt(0)};`).replace(/\r?\n/g, " ");
  const link = (label: unknown, url: unknown) => {
    const href = safeUrl(url, /^(https?:\/\/|mailto:)/i);
    return href ? `[${escape(label)}](<${href.replace(/[<>\\]/g, encodeURIComponent)}>)` : escape(label);
  };
  const items = data.items ?? data.steps ?? data.events ?? data.pairs;
  if (!Array.isArray(items)) return [link(data.title, data.url), escape(data.description)].filter(Boolean).join("\n\n");
  return asRecords(items).map((item) => {
    const title = link(item.title ?? item.label ?? item.k, item.href);
    const detail = [item.time, item.status, item.badge, item.meta, item.detail, item.v].map(escape).filter(Boolean).join(" · ");
    return `- **${title}**${detail ? `: ${detail}` : ""}`;
  }).join("\n");
}

function FieldShell({ label, trailing, children }: { label: string; trailing?: ReactNode; children: ReactNode }) {
  return (
    <label className="block space-y-1 text-xs">
      <span className="flex items-center justify-between text-[var(--text-secondary)]">
        <span>{label}</span>
        {trailing}
      </span>
      {children}
    </label>
  );
}

type BlockActionProps = {
  block: CanvasCard; sessionId: string; version: number; turnId?: string;
  onSurfaceAction?: SurfaceActionHandler; readOnly?: boolean; surfaceId?: string;
};

function ActionsBlock({ block, sessionId, version, turnId, onSurfaceAction }: BlockActionProps) {
  const buttons = asRecords(block.data?.buttons).filter((i) => /^[\w-]{1,64}$/.test(asString(i.id)) && asString(i.label));
  const { busyId, confirmed, error, submit } = useCanvasAction({ sessionId, blockId: block.id, version, turnId, onSurfaceAction });

  return (
    <div className="space-y-2">
      <div className="flex flex-wrap gap-2">
        {buttons.map((item) => {
          const id = asString(item.id);
          const isBusy = busyId === id;
          const isConfirmed = confirmed?.id === id;
          return (
            <button
              key={id}
              type="button"
              disabled={Boolean(busyId)}
              onClick={() => void submit(id)}
              className={`inline-flex items-center gap-1.5 rounded-md border px-3 py-1.5 text-[13px] font-medium transition hover:bg-[var(--surface-hover)] disabled:opacity-50 ${
                ACTION_BUTTON_STYLES[asString(item.style)] ?? ACTION_BUTTON_STYLES.default
              }`}
            >
              {isBusy && <Loader2 className="h-3 w-3 animate-spin" />}
              {!isBusy && isConfirmed && <Check className="h-3 w-3 text-[var(--success)]" />}
              <span>{isConfirmed ? confirmed.text : asText(item.label)}</span>
            </button>
          );
        })}
      </div>
      {error && <p role="alert" className="text-xs text-[var(--danger)]">{error}</p>}
    </div>
  );
}

function buildInitialControlValues(fields: Record<string, unknown>[]): Record<string, unknown> {
  const init: Record<string, unknown> = {};
  for (const f of fields) {
    const id = asString(f.id);
    if (!id) continue;
    if (f.value !== undefined && f.value !== null) init[id] = f.value;
    else if (f.type === "toggle") init[id] = false;
    else if (f.type === "range") init[id] = typeof f.min === "number" ? f.min : 0;
    else if (f.type === "select" || f.type === "segmented") init[id] = normalizeFieldOptions(f.options)[0]?.value ?? "";
    else init[id] = "";
  }
  return init;
}

function ControlsBlock({ block, sessionId, version, turnId, onSurfaceAction }: BlockActionProps) {
  const data = block.data ?? {};
  const actionId = asString(data.actionId);
  const submitLabel = asString(data.submitLabel) || "Apply";
  const fields = asRecords(data.fields);
  const [values, setValues] = useState<Record<string, unknown>>(() => buildInitialControlValues(fields));
  const dirtyRef = useRef(false);
  const { busyId, confirmed, error, clearConfirmed, submit } = useCanvasAction({
    sessionId, blockId: block.id, version, turnId, onSurfaceAction, confirmMs: 2500, defaultConfirm: "Applied",
    failureMessage: "Could not submit controls.", notStartedMessage: "The controls could not start a turn. Try again when ready.",
  });

  const fieldsSignature = JSON.stringify(fields);
  const syncedRef = useRef(`${version}:${fieldsSignature}`);
  useEffect(() => {
    const nextSig = `${version}:${fieldsSignature}`;
    if (nextSig !== syncedRef.current && !dirtyRef.current) {
      syncedRef.current = nextSig;
      setValues(buildInitialControlValues(asRecords(block.data?.fields)));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version, fieldsSignature]);

  const updateValue = (id: string, nextVal: unknown) => {
    dirtyRef.current = true;
    clearConfirmed();
    setValues((prev) => ({ ...prev, [id]: nextVal }));
  };

  const busy = Boolean(busyId);
  return (
    <form onSubmit={(e) => { e.preventDefault(); void submit(actionId, values).then((ok) => { if (ok) dirtyRef.current = false; }); }} className="space-y-3">
      <div className="grid grid-cols-1 items-end gap-3 sm:grid-cols-2">
        {fields.map((field) => {
          const id = asString(field.id);
          const ftype = asString(field.type);
          const label = asString(field.label);
          const val = values[id];
          const options = normalizeFieldOptions(field.options);

          if (ftype === "toggle") {
            return (
              <label key={id} className="flex min-h-[34px] cursor-pointer items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1.5 text-xs">
                <span className="text-[var(--text-secondary)]">{label}</span>
                <input type="checkbox" checked={Boolean(val)} onChange={(e) => updateValue(id, e.target.checked)} className="h-3.5 w-3.5 accent-[var(--accent)]" />
              </label>
            );
          }
          if (ftype === "range") {
            const min = typeof field.min === "number" ? field.min : 0;
            const num = typeof val === "number" ? val : min;
            return (
              <FieldShell key={id} label={label} trailing={<span className="font-mono tabular-nums text-[var(--text)]">{num}</span>}>
                <div className="flex min-h-[34px] items-center rounded-lg border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5">
                  <input type="range" min={min} max={typeof field.max === "number" ? field.max : 100} step={typeof field.step === "number" ? field.step : 1} value={num} onChange={(e) => updateValue(id, Number(e.target.value))} className="w-full accent-[var(--accent)]" />
                </div>
              </FieldShell>
            );
          }
          if (ftype === "segmented") {
            return (
              <div key={id} className="space-y-1 text-xs sm:col-span-2">
                <span className="block text-[var(--text-secondary)]">{label}</span>
                <div className="inline-flex flex-wrap gap-1 rounded-lg border border-[var(--border)] bg-[var(--bg-subtle)] p-1">
                  {options.map((opt) => (
                    <button
                      key={opt.value}
                      type="button"
                      onClick={() => updateValue(id, opt.value)}
                      className={`rounded-md px-2.5 py-1 text-[13px] font-medium transition ${
                        String(val ?? "") === opt.value ? "bg-[var(--surface-active)] text-[var(--text)] shadow-xs" : "text-[var(--text-secondary)] hover:text-[var(--text)]"
                      }`}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>
            );
          }
          if (ftype === "select") {
            return (
              <FieldShell key={id} label={label}>
                <select value={String(val ?? "")} onChange={(e) => updateValue(id, e.target.value)} className={`${CONTROL_INPUT_CLS} pr-7`}>
                  {options.map((opt) => <option key={opt.value} value={opt.value}>{opt.label}</option>)}
                </select>
              </FieldShell>
            );
          }
          return (
            <FieldShell key={id} label={label}>
              <input type="text" value={String(val ?? "")} placeholder={asString(field.placeholder)} onChange={(e) => updateValue(id, e.target.value)} className={CONTROL_INPUT_CLS} />
            </FieldShell>
          );
        })}
      </div>

      <div className="flex flex-wrap items-center gap-2.5">
        <button type="submit" disabled={busy || !actionId} className="inline-flex items-center gap-1.5 rounded-md border border-[var(--accent-ring)] bg-[var(--accent-soft)] px-3 py-1.5 text-[13px] font-medium text-[var(--accent)] transition hover:bg-[var(--accent)]/20 disabled:opacity-50">
          {busy && <Loader2 className="h-3 w-3 animate-spin" />}
          <span>{busy ? "Sending…" : submitLabel}</span>
        </button>
        {confirmed && !busy && (
          <span role="status" className="inline-flex items-center gap-1 text-xs font-medium text-[var(--success)]">
            <Check className="h-3.5 w-3.5" /> {confirmed.text}
          </span>
        )}
        {error && <span role="alert" className="text-xs text-[var(--danger)]">{error}</span>}
      </div>
    </form>
  );
}

function SvgBlock({ block, fullBleed }: { block: CanvasCard; fullBleed?: boolean }) {
  const data = block.data ?? {};
  const { copied, copy } = useCopyState();
  const sanitized = DOMPurify.sanitize(asString(data.svg), {
    USE_PROFILES: { svg: true, svgFilters: true },
    FORBID_TAGS: ["script", "foreignObject"],
  });
  const svgWithXmlns = sanitized.includes("xmlns=") ? sanitized : sanitized.replace("<svg", '<svg xmlns="http://www.w3.org/2000/svg"');
  const height = typeof data.height === "number" ? Math.max(80, Math.min(1600, data.height)) : undefined;
  const maxHeight = typeof data.maxHeight === "number" ? Math.max(120, Math.min(2400, data.maxHeight)) : undefined;
  const label = asString(data.alt) || block.title || "Vector graphic";
  const filename = `${sanitizeFilename(block.title || block.id, "diagram")}.svg`;
  const buttons = [
    { key: "copy", onClick: () => copy(sanitized), title: copied ? "Copied SVG" : "Copy SVG", ariaLabel: "Copy SVG", icon: copied ? <Check size={11} className="text-[var(--success)]" /> : <Copy size={11} /> },
    { key: "dl", onClick: () => downloadBlob(svgWithXmlns, "image/svg+xml;charset=utf-8", filename), title: "Download SVG", ariaLabel: "Download SVG", icon: <Download size={11} /> },
    { key: "fs", onClick: () => useAppStore.getState().openLightbox({ src: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svgWithXmlns)}`, alt: label, downloadName: filename }), title: "Full screen SVG", ariaLabel: "Full screen SVG", icon: <Maximize2 size={11} /> },
  ];

  return (
    <div className="group/svg relative w-full">
      <div className="pointer-events-none absolute top-1.5 right-1.5 z-10 flex items-center gap-1 opacity-0 transition group-hover/svg:opacity-100 focus-within:opacity-100">
        {buttons.map(({ key, onClick, title, ariaLabel, icon }) => (
          <button key={key} type="button" onClick={onClick} title={title} aria-label={ariaLabel} className={OVERLAY_BTN_CLS}>{icon}</button>
        ))}
      </div>
      <div
        role="img"
        aria-label={label}
        className={`flex w-full items-center justify-center overflow-x-auto [&_svg]:h-auto [&_svg]:max-w-full [&_svg]:w-full ${fullBleed ? "h-full p-4" : ""}`}
        style={{ ...(height ? { minHeight: height } : {}), ...(maxHeight ? { maxHeight } : {}) }}
        dangerouslySetInnerHTML={{ __html: sanitized }}
      />
    </div>
  );
}

function CodeBlockCard({ content, language }: { content: string; language?: string }) {
  const codeRef = useRef<HTMLElement>(null);
  useEffect(() => {
    const el = codeRef.current;
    if (!el) return;
    el.textContent = content;
    el.removeAttribute("data-highlighted");
    if (!language) return;
    let cancelled = false;
    void loadHighlighter().then((hljs) => {
      if (cancelled || !codeRef.current || !hljs.getLanguage(language)) return;
      codeRef.current.className = `language-${language}`;
      hljs.highlightElement(codeRef.current);
    });
    return () => { cancelled = true; };
  }, [content, language]);

  return (
    <div className="overflow-hidden rounded-lg border border-[var(--border)] bg-[var(--code-bg)]">
      <div className="flex items-center justify-between border-b border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1 text-[11px] text-[var(--text-muted)]">
        <span className="font-mono">{language || "code"}</span>
        <CopyButton text={content} iconSize={11} />
      </div>
      <pre className="max-h-96 overflow-auto p-3 text-xs leading-relaxed">
        <code ref={codeRef} className={language ? `language-${language}` : undefined}>{content}</code>
      </pre>
    </div>
  );
}

export function CanvasBlockContent({
  block, sessionId, version, turnId, onSurfaceAction, readOnly = false, surfaceId, fullBleed = false, inline = false,
}: BlockActionProps & { fullBleed?: boolean; inline?: boolean }) {
  const openFileInInspector = useAppStore((state) => state.openFileInInspector);
  const data = block.data ?? {};
  const content = asString(data.text);
  const kind = block.type ?? block.kind ?? (block.html ? "html" : "markdown");

  switch (kind) {
    case "markdown":
      return <Markdown text={block.markdown ?? content} sessionId={sessionId} onOpenFile={openFileInInspector} />;
    case "kpi": {
      const trend = TREND_META[asString(data.trend)] ?? { cls: "text-[var(--text-secondary)]", prefix: "" };
      return (
        <div className="space-y-1">
          <p className="text-xs text-[var(--text-secondary)]">{asText(data.label)}</p>
          <p className="text-2xl font-semibold tabular-nums">{asText(data.value)}</p>
          {data.delta != null && <p className={`text-xs font-medium ${trend.cls}`}>{trend.prefix}{asText(data.delta)}</p>}
          {Array.isArray(data.sparkline) && data.sparkline.length > 0 && (
            <CanvasChart compact data={{ kind: "line", series: [{ name: asText(data.label), points: data.sparkline.map((v, i) => [i, v]) }] }} />
          )}
        </div>
      );
    }
    case "table": {
      const columns = asRecords(data.columns);
      const rows = asRecords(data.rows);
      const shown = rows.slice(0, typeof data.maxRows === "number" ? data.maxRows : rows.length);
      const align = (col: Record<string, unknown>) => ALIGN_CLS[asString(col.align)] ?? "text-left";
      return (
        <div className="max-h-96 overflow-x-auto overflow-y-auto">
          <table className="w-full text-xs break-normal wrap-normal">
            <thead className="sticky top-0 bg-[var(--surface-elevated)]">
              <tr>{columns.map((col, i) => <th key={i} scope="col" className={`p-2 whitespace-nowrap ${align(col)}`}>{asText(col.label)}</th>)}</tr>
            </thead>
            <tbody>
              {shown.map((row, i) => (
                <tr key={i} className="border-b">{columns.map((col, j) => <td key={j} className={`p-2 ${align(col)}`}>{asText(row[asString(col.key)])}</td>)}</tr>
              ))}
            </tbody>
          </table>
          {shown.length < rows.length && <p className="p-2 text-xs text-[var(--text-muted)]">{shown.length} of {rows.length} rows</p>}
        </div>
      );
    }
    case "chart":
      return <CanvasChart data={data} />;
    case "svg":
      return <SvgBlock block={block} fullBleed={fullBleed} />;
    case "image": {
      const src = imageSource(data.src, sessionId);
      if (!src) return null;
      const alt = asText(data.alt) || block.title || "Canvas image";
      const openFull = () => useAppStore.getState().openLightbox({ src, alt, downloadName: block.title || undefined });
      return (
        <div className="group/canvas-img relative">
          <button type="button" onClick={openFull} className="block w-full cursor-zoom-in" title="View full screen">
            <img
              src={src} loading="lazy" referrerPolicy="no-referrer" alt={alt}
              className={data.fit === "cover"
                ? `max-h-96 w-full rounded-lg object-cover ${inline ? (ASPECTS[block.aspect ?? ""] ?? "") : ""}`
                : "mx-auto h-auto max-h-96 w-auto max-w-full rounded-lg object-contain"}
            />
          </button>
          <div className="absolute right-2 top-2 flex items-center gap-1 opacity-0 transition group-hover/canvas-img:opacity-100 focus-within:opacity-100">
            <button type="button" onClick={openFull} aria-label={`Full screen ${alt}`} title="Full screen" className={IMG_OVERLAY_BTN_CLS}><Maximize2 size={13} /></button>
            {!src.startsWith("data:") && (
              <a href={src} target="_blank" rel="noopener noreferrer" aria-label={`Open ${alt} in new tab`} title="Open in new tab" className={IMG_OVERLAY_BTN_CLS}><ExternalLink size={13} /></a>
            )}
            <a href={src} download={block.title || true} aria-label={`Download ${alt}`} title="Download" className={IMG_OVERLAY_BTN_CLS}><Download size={13} /></a>
          </div>
        </div>
      );
    }
    case "code":
      return <CodeBlockCard content={content} language={asString(data.language) || undefined} />;
    case "callout":
      return <p className="whitespace-pre-wrap">{content}</p>;
    case "list":
    case "steps":
    case "timeline":
    case "kv":
    case "link-card":
      return <Markdown text={legacyMarkdown(data)} sessionId={sessionId} onOpenFile={openFileInInspector} />;
    case "actions":
      return <ActionsBlock block={block} sessionId={sessionId} version={version} turnId={turnId} onSurfaceAction={onSurfaceAction} />;
    case "controls":
      return <ControlsBlock block={block} sessionId={sessionId} version={version} turnId={turnId} onSurfaceAction={onSurfaceAction} />;
    case "html":
      return <SandboxedWidgetFrame key={`${surfaceId ?? sessionId}:${turnId ?? "panel"}:${block.id}`} block={block} html={block.html ?? asString(data.html)} sessionId={sessionId} version={version} turnId={turnId} onSurfaceAction={onSurfaceAction} readOnly={readOnly} surfaceId={surfaceId} fullBleed={fullBleed} inline={inline} />;
    default:
      return <p className="text-xs text-[var(--text-muted)]">Unsupported Canvas block.</p>;
  }
}

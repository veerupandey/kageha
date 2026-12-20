import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, ChevronRight, Download, ExternalLink, File, Folder, Maximize2, RefreshCw } from "lucide-react";
import { api } from "../../lib/api";
import { languageForPath, loadHighlighter } from "../../lib/highlight";
import { classifyMediaKind, sessionFileUrl } from "../../lib/sessionFiles";
import type { SessionFileEntry } from "../../lib/types";
import { useAppStore } from "../../store/appStore";
import { Markdown } from "../chat/Markdown";
import { CopyButton } from "./canvasShared";

type TreeNode = { name: string; path: string; directory: boolean; children: Map<string, TreeNode>; file?: SessionFileEntry };

const CONTROL_CLS =
  "rounded-md p-1.5 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] focus-visible:outline-2 focus-visible:outline-[var(--accent)]";
const MAX_PREVIEW_BYTES = 512 * 1024;
const TEXT_EXT_RE =
  /^(?:[cm]?[jt]sx?|json|ya?ml|toml|rs|py|sh|bash|zsh|css|html?|xml|txt|log|csv|tsv|sql|ini|conf|cfg|lock|go|java|c|cpp|h|rb|swift|vue|svelte|env)$/;
const errorText = (err: unknown) => (err instanceof Error ? err.message : "Could not load session artifacts.");
const isSessionArtifactPath = (p: string) => /^(?:workspace\/|outputs\/|inputs\/|artifacts\/)/.test(p);

async function readTruncatedText(response: Response): Promise<string> {
  const reader = response.body?.getReader();
  if (!reader) return "";
  const decoder = new TextDecoder();
  let size = 0;
  let result = "";
  try {
    while (size < MAX_PREVIEW_BYTES) {
      const chunk = await reader.read();
      if (chunk.done) return result + decoder.decode();
      result += decoder.decode(chunk.value.subarray(0, MAX_PREVIEW_BYTES - size), { stream: true });
      size += chunk.value.byteLength;
    }
    return result + decoder.decode() + "\n\n[Preview truncated — download the complete file.]";
  } finally {
    await reader.cancel();
  }
}

function buildTree(files: SessionFileEntry[]) {
  const root = new Map<string, TreeNode>();
  for (const file of files) {
    const parts = file.path.split("/").filter(Boolean);
    let branch = root;
    parts.forEach((name, idx) => {
      const path = parts.slice(0, idx + 1).join("/");
      const isDir = idx < parts.length - 1 || Boolean(file.is_dir);
      let node = branch.get(name);
      if (!node) {
        node = { name, path, directory: isDir, children: new Map() };
        branch.set(name, node);
      }
      if (idx === parts.length - 1) node.file = file;
      if (isDir) node.directory = true;
      branch = node.children;
    });
  }
  return root;
}

function FileTree({ nodes, selected, onSelect }: { nodes: Map<string, TreeNode>; selected?: string; onSelect: (path: string) => void }) {
  const ordered = [...nodes.values()].sort((a, b) => Number(b.directory) - Number(a.directory) || a.name.localeCompare(b.name));
  return (
    <ul className="space-y-0.5">
      {ordered.map((node) => <FileNode key={node.path} node={node} selected={selected} onSelect={onSelect} />)}
    </ul>
  );
}

function FileNode({ node, selected, onSelect }: { node: TreeNode; selected?: string; onSelect: (path: string) => void }) {
  const [expanded, setExpanded] = useState(true);
  const active = selected === node.file?.path;
  return (
    <li>
      <button
        title={node.file?.path ?? node.path}
        data-file-path={node.file?.path}
        aria-expanded={node.directory ? expanded : undefined}
        aria-current={active ? "true" : undefined}
        className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${
          active ? "bg-[var(--accent-soft)] text-[var(--accent)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
        }`}
        onClick={() => (node.directory ? setExpanded(!expanded) : node.file && onSelect(node.file.path))}
      >
        {node.directory ? <>{expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}<Folder size={14} /></> : <File size={14} className="ml-5 shrink-0" />}
        <span className="truncate">{node.name}</span>
      </button>
      {node.directory && expanded && <div className="ml-3 border-l pl-1"><FileTree nodes={node.children} selected={selected} onSelect={onSelect} /></div>}
    </li>
  );
}

export function FilesInspector() {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const version = useAppStore((s) => s.artifactVersion);
  const path = useAppStore((s) => s.selectedFilePath);
  const selectedLine = useAppStore((s) => s.selectedFileLine);
  const openFile = useAppStore((s) => s.openFileInInspector);
  const [listing, setListing] = useState<{ key: string; files: SessionFileEntry[]; error?: string } | null>(null);
  const [refresh, setRefresh] = useState(0);
  const requestKey = `${sessionId}:${version}:${refresh}`;
  const loading = listing?.key !== requestKey;
  const files = !loading ? listing.files : [];
  const error = !loading ? listing.error : null;
  const tree = useMemo(() => buildTree(files), [files]);

  useEffect(() => {
    if (!sessionId) return;
    let cancelled = false;
    void api.listSessionFiles(sessionId)
      .then((res) => { if (!cancelled) setListing({ key: requestKey, files: (res.files ?? []).filter((f) => typeof f.path === "string") }); })
      .catch((reason: unknown) => { if (!cancelled) setListing({ key: requestKey, files: [], error: errorText(reason) }); });
    return () => { cancelled = true; };
  }, [sessionId, requestKey]);

  if (!sessionId) return <p className="p-6 text-sm text-[var(--text-muted)]">Open a session to explore its files.</p>;
  const fileCount = files.filter((entry) => !entry.is_dir).length;
  const normalizedPath = path?.replace(/^(\.\/)+/, "") ?? null;
  const artifact = normalizedPath
    ? files.find((entry) => !entry.is_dir && (entry.path === normalizedPath || entry.path === `workspace/${normalizedPath}`))
    : undefined;
  const isSessionArtifact = Boolean(artifact) || Boolean(normalizedPath && isSessionArtifactPath(normalizedPath));
  const file = normalizedPath ? artifact ?? { path: normalizedPath, name: normalizedPath.split("/").pop() || normalizedPath } : null;

  return (
    <section aria-label="Session files" className="flex h-full min-h-0 flex-col">
      {!file && <div className="flex shrink-0 items-center justify-between border-b px-4 py-2">
        <p role="status" className="text-xs text-[var(--text-muted)]">{loading ? "Refreshing files…" : `${fileCount} ${fileCount === 1 ? "file" : "files"}`}</p>
        <button className={CONTROL_CLS} aria-label="Refresh files" disabled={loading} onClick={() => setRefresh((v) => v + 1)}><RefreshCw size={14} /></button>
      </div>}
      {error && <p role="alert" className="border-b bg-[var(--danger-soft)] px-4 py-3 text-xs text-[var(--danger)]">{error}</p>}
      {!file && (
        <div className="min-h-0 flex-1 overflow-auto p-3">
          {files.length > 0 && <FileTree nodes={tree} selected={path ?? undefined} onSelect={openFile} />}
          {!loading && !error && !files.length && <p className="p-6 text-center text-sm text-[var(--text-secondary)]">Files will appear as work progresses.</p>}
        </div>
      )}
      {file && loading && <p role="status" className="p-4 text-xs text-[var(--text-muted)]">Loading preview…</p>}
      {file && !loading && !error && <FilePreview key={`${requestKey}:${file.path}`} sessionId={sessionId} file={file} artifact={isSessionArtifact} highlightLine={selectedLine} />}
    </section>
  );
}

function previewKind(file: SessionFileEntry) {
  const media = classifyMediaKind(file.path, file.mime);
  if (media === "image" || media === "video" || media === "audio") return media;
  const mime = file.mime?.toLowerCase() ?? "";
  const ext = file.path.split(".").pop()?.toLowerCase() ?? "";
  if (mime === "application/pdf" || ext === "pdf") return "pdf";
  if (mime === "text/html" || ext === "html" || ext === "htm") return "html";
  if (ext === "mmd" || ext === "mermaid") return "mermaid";
  if (["md", "markdown", "mdown"].includes(ext) || mime === "text/markdown") return "markdown";
  if (mime.startsWith("text/") || TEXT_EXT_RE.test(ext) || !ext || ["Dockerfile", "Makefile", "LICENSE"].includes(file.name)) return "text";
  return "download";
}

function FilePreview({ sessionId, file, artifact, highlightLine }: { sessionId: string; file: SessionFileEntry; artifact: boolean; highlightLine?: number | null }) {
  const url = artifact ? sessionFileUrl(sessionId, file.path) : `/api/project/file?path=${encodeURIComponent(file.path)}`;
  const kind = previewKind(file);
  const [view, setView] = useState({ line: highlightLine, source: Boolean(highlightLine) });
  if (view.line !== highlightLine) setView({ line: highlightLine, source: Boolean(highlightLine) });
  const content = useRef<HTMLDivElement>(null);
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [lineage, setLineage] = useState<{ freshness: "fresh" | "stale" | "unknown"; source_count: number; stale_count: number; sources: Array<{ receipt_id: number; kind: string; operation: string; source?: string | null; status: string; summary: string }> } | null>(null);

  useEffect(() => {
    if (!artifact) return;
    const controller = new AbortController();
    void fetch(`/api/sessions/${encodeURIComponent(sessionId)}/workspace/lineage?path=${encodeURIComponent(file.path)}`, { credentials: "same-origin", signal: controller.signal })
      .then((res) => (res.ok && res.headers.get("content-type")?.includes("application/json") ? res.json() : null))
      .then((data) => { if (!controller.signal.aborted && data && typeof data.source_count === "number") setLineage(data); })
      .catch(() => {});
    return () => controller.abort();
  }, [sessionId, file.path, artifact]);

  useEffect(() => {
    if (kind !== "text" && kind !== "markdown" && kind !== "html" && kind !== "mermaid") return;
    const controller = new AbortController();
    void fetch(url, { credentials: "same-origin", signal: controller.signal })
      .then((response) => {
        if (!response.ok) throw new Error(response.status === 413 ? "File exceeds preview size limit — download to inspect." : response.status === 403 ? "File is outside the workspace." : `File preview failed (${response.status})`);
        return readTruncatedText(response);
      })
      .then((value) => { if (!controller.signal.aborted) setText(value); })
      .catch((reason: unknown) => { if (!controller.signal.aborted) setError(errorText(reason)); });
    return () => controller.abort();
  }, [url, kind]);

  const openLightbox = () =>
    useAppStore.getState().openLightbox({ src: url, alt: file.name || file.path, downloadName: file.name || file.path.split("/").pop() });

  const fullHeightFrame = !error && (kind === "pdf" || kind === "html");

  return (
    <div data-file-path={file.path} className="flex min-h-0 flex-1 flex-col">
      <header className="flex shrink-0 items-center gap-2 px-4 py-2 text-xs">
        <span className="min-w-0 flex-1 truncate text-[var(--text-secondary)]" title={file.path}>{file.path.split("/").slice(0, -1).join(" / ") || (artifact ? "Session files" : "Workspace")}</span>
        {highlightLine && <button type="button" aria-label={`Show line ${highlightLine}`} className="rounded-md bg-[var(--accent-soft)] px-1.5 py-0.5 font-mono text-[var(--accent)] focus-visible:outline-2 focus-visible:outline-[var(--accent)]" onClick={() => {
          setView({ line: highlightLine, source: true });
          content.current?.querySelector('[data-highlighted-line="true"]')?.scrollIntoView?.({ block: "center" });
        }}>L{highlightLine}</button>}
        {(kind === "markdown" || kind === "mermaid") && <button type="button" aria-label={view.source ? "View rendered" : "View source"} onClick={() => setView({ line: highlightLine, source: !view.source })} className={`${CONTROL_CLS} text-[13px]`}>{view.source ? "Rendered" : "Source"}</button>}
        {kind === "image" && <button type="button" aria-label="View image full screen" onClick={openLightbox} className={CONTROL_CLS}><Maximize2 size={14} /></button>}
        {["image", "video", "audio", "pdf", "html"].includes(kind) && <a href={url} target="_blank" rel="noopener noreferrer" aria-label="Open in new tab" className={CONTROL_CLS}><ExternalLink size={14} /></a>}
        <a href={url} download aria-label="Download file" className={CONTROL_CLS}><Download size={14} /></a>
      </header>
      {lineage && lineage.source_count > 0 && (
        <details className="shrink-0 border-b border-[var(--border)] bg-[var(--surface-soft)] px-4 py-1.5 text-xs">
          <summary className="flex cursor-pointer list-none items-center gap-2 text-[var(--text-secondary)]">
            <span>{lineage.source_count} {lineage.source_count === 1 ? "source" : "sources"}</span>
            <span className={`rounded-full px-1.5 py-0.5 text-[11px] font-medium ${lineage.freshness === "stale" ? "bg-[var(--danger-soft)] text-[var(--danger)]" : lineage.freshness === "fresh" ? "bg-[var(--accent-soft)] text-[var(--accent)]" : "bg-[var(--surface-hover)] text-[var(--text-muted)]"}`}>
              {lineage.freshness === "stale" ? `Stale (${lineage.stale_count})` : lineage.freshness === "fresh" ? "Fresh" : "Unknown"}
            </span>
            {lineage.freshness === "stale" && (
              <button
                type="button"
                onClick={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  const staleList = lineage.sources.filter((s) => s.status === "stale" || s.status === "missing").map((s) => s.source ?? s.operation).join(", ");
                  void useAppStore.getState().sendMessage(`Refresh \`${file.path}\` from its updated sources${staleList ? ` (${staleList})` : ""}.`, { sessionId });
                }}
                className="ml-auto rounded-md bg-[var(--accent-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--accent)] hover:bg-[var(--accent)] hover:text-[var(--bg)]"
              >
                Refresh
              </button>
            )}
          </summary>
          <ul className="mt-1.5 space-y-1 text-[11px] text-[var(--text-muted)]">
            {lineage.sources.map((src) => (
              <li key={`${src.receipt_id}:${src.kind}`} className="flex items-center justify-between gap-2">
                <span className="truncate font-mono">{src.source ?? src.operation}</span>
                <span className="shrink-0">{src.kind} · {src.status}</span>
              </li>
            ))}
          </ul>
        </details>
      )}
      <div ref={content} className={fullHeightFrame ? "flex min-h-0 flex-1 flex-col overflow-hidden p-2 pt-0" : "min-h-0 flex-1 space-y-3 overflow-auto p-4 pt-1"}>
        {error ? <p role="alert" className="text-xs text-[var(--danger)]">{error}</p> : <>
          {kind === "image" && (
            <button type="button" onClick={openLightbox} className="block w-full cursor-zoom-in" title="View full screen">
              <img src={url} alt={file.name || file.path} className="mx-auto h-auto max-w-full rounded-md" onError={() => setError("Could not load this image.")} />
            </button>
          )}
          {kind === "video" && <video controls preload="metadata" src={url} className="w-full rounded-md" onError={() => setError("Could not play this video. Download it to view locally.")} />}
          {kind === "audio" && <audio controls preload="metadata" src={url} className="w-full" onError={() => setError("Could not play this audio. Download it to listen locally.")} />}
          {kind === "pdf" && <iframe title={file.name || "PDF preview"} src={url} className="h-full min-h-0 w-full flex-1 rounded-md border border-[var(--border)] bg-[var(--surface)]" />}
          {kind === "html" && (text === null ? <p role="status" className="text-xs text-[var(--text-muted)]">Loading preview…</p> : (
            <div className="flex h-full min-h-0 flex-1 flex-col gap-2">
              {file.path.lastIndexOf("/") > 0 && <div className="flex justify-end text-[13px]">
                <button
                  type="button"
                  onClick={() => void useAppStore.getState().openPreviewInInspector(sessionId, { dir_path: file.path.slice(0, file.path.lastIndexOf("/")) })}
                  className="shrink-0 rounded-md bg-[var(--accent)] px-2.5 py-1 text-xs font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)]"
                >
                  Open in App Preview
                </button>
              </div>}
              <iframe title={file.name || "HTML preview"} srcDoc={`<base href="${new URL(url, window.location.origin).href}">${text}`} sandbox="" className="h-full min-h-0 w-full flex-1 rounded-md border border-[var(--border)] bg-[var(--surface)]" />
            </div>
          ))}
          {(kind === "text" || kind === "markdown" || kind === "mermaid") && (
            text === null ? <p role="status" className="text-xs text-[var(--text-muted)]">Loading preview…</p>
              : view.source ? <CodeFilePreview path={file.path} text={text} highlightLine={highlightLine} />
              : kind === "mermaid" ? <Markdown text={`\`\`\`mermaid\n${text}\n\`\`\``} />
              : kind === "markdown" ? (
                <Markdown
                  text={text}
                  sessionId={artifact ? sessionId : undefined}
                  baseDir={artifact && file.path.includes("/") ? file.path.slice(0, file.path.lastIndexOf("/")) : undefined}
                  onOpenFile={artifact ? (nextPath) => useAppStore.getState().openFileInInspector(nextPath) : undefined}
                />
              )
              : <CodeFilePreview path={file.path} text={text} highlightLine={highlightLine} />
          )}
          {kind === "download" && <p className="text-sm text-[var(--text-muted)]">Download this file to view it.</p>}
        </>}
      </div>
    </div>
  );
}

/**
 * Splits highlight.js HTML into per-line fragments while balancing open `<span>`
 * elements across newlines so multi-line comments and template literals stay valid.
 */
export function splitHighlightedHtmlLines(html: string): string[] {
  const openTags: string[] = [];
  return html.split("\n").map((rawLine) => {
    const prefix = openTags.join("");
    const tagRe = /<\/?span\b[^>]*>/gi;
    let match: RegExpExecArray | null;
    while ((match = tagRe.exec(rawLine)) !== null) {
      if (match[0].startsWith("</")) openTags.pop();
      else openTags.push(match[0]);
    }
    return `${prefix}${rawLine}${"</span>".repeat(openTags.length)}`;
  });
}

function CodeFilePreview({ path, text, highlightLine }: { path: string; text: string; highlightLine?: number | null }) {
  const lineRef = useRef<HTMLDivElement>(null);
  const [highlightedLines, setHighlightedLines] = useState<string[] | null>(null);
  const language = languageForPath(path);

  useEffect(() => { if (highlightLine) lineRef.current?.scrollIntoView?.({ block: "center" }); }, [highlightLine, text]);

  useEffect(() => {
    if (!language) { setHighlightedLines(null); return; }
    let cancelled = false;
    void loadHighlighter().then((hljs) => {
      if (!cancelled) setHighlightedLines(hljs.getLanguage(language) ? splitHighlightedHtmlLines(hljs.highlight(text, { language, ignoreIllegals: true }).value) : null);
    });
    return () => { cancelled = true; };
  }, [language, text]);

  const lines = useMemo(() => text.split("\n"), [text]);

  return (
    <div className="overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--code-bg)]">
      <div className="flex items-center justify-between border-b border-[var(--border)] bg-[var(--bg-subtle)] px-3 py-1.5 text-xs text-[var(--text-muted)]">
        <span className="font-mono">{language ?? "text"}</span>
        <CopyButton text={text} />
      </div>
      <div className="hljs overflow-x-auto bg-transparent py-2 font-mono text-sm leading-relaxed">
        {lines.map((line, idx) => {
          const num = idx + 1;
          const active = Boolean(highlightLine && num === highlightLine);
          const htmlLine = highlightedLines?.[idx];
          return (
            <div key={num} ref={active ? lineRef : undefined} data-line={num} data-highlighted-line={active || undefined} className={`flex px-3 ${active ? "bg-[var(--accent-soft)] text-[var(--text)]" : ""}`}>
              <span className="mr-3 w-8 shrink-0 select-none text-right text-[var(--text-muted)] opacity-60">{num}</span>
              {htmlLine !== undefined
                ? <span className="whitespace-pre" dangerouslySetInnerHTML={{ __html: htmlLine || " " }} />
                : <span className="whitespace-pre">{line}</span>}
            </div>
          );
        })}
      </div>
    </div>
  );
}

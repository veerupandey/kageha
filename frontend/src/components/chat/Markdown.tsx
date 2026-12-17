import { memo, useEffect, useMemo, useRef } from "react";
import { marked } from "marked";
import DOMPurify from "dompurify";
import { loadHighlighter } from "../../lib/highlight";
import { classifyMediaKind, safeRelativeSessionPath, sessionFileUrl } from "../../lib/sessionFiles";
import { useAppStore } from "../../store/appStore";

let katexStylesLoaded = false;
function loadKatexWithStyles() {
  if (!katexStylesLoaded) {
    katexStylesLoaded = true;
    void import("katex/dist/katex.min.css");
  }
  return import("katex");
}

/**
 * Splits streaming Markdown into completed top-level blocks + a trailing active block
 * without splitting inside fenced code blocks. Completed blocks are memoized so each
 * rAF frame only re-parses the trailing active block (O(L) instead of O(L^2)).
 */
function splitStreamingBlocks(text: string): string[] {
  if (!text) return [];
  const lines = text.split("\n");
  const blocks: string[] = [];
  let current: string[] = [];
  let inFence = false;
  let fenceChar = "";

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trimStart();
    if (!inFence && (trimmed.startsWith("```") || trimmed.startsWith("~~~"))) {
      inFence = true;
      fenceChar = trimmed.slice(0, 3);
      current.push(line);
      continue;
    }
    if (inFence && trimmed.startsWith(fenceChar)) {
      inFence = false;
      current.push(line);
      continue;
    }
    if (!inFence && line.trim() === "" && current.length > 0) {
      // Flush block on blank-line separator outside fences
      blocks.push(current.join("\n"));
      current = [];
      continue;
    }
    current.push(line);
  }
  if (current.length > 0) {
    blocks.push(current.join("\n"));
  }
  return blocks;
}

const StreamingMarkdownBlock = memo(function StreamingMarkdownBlock({
  text, sessionId, baseDir,
}: { text: string; sessionId?: string | null; baseDir?: string | null }) {
  const html = useMemo(() => renderHtml(text, sessionId, baseDir), [text, sessionId, baseDir]);
  return <div dangerouslySetInnerHTML={{ __html: html }} />;
});

marked.setOptions({ gfm: true, breaks: true });

const INLINE_MATH_RE = /(?<!\\)\$(?!\s|\d+(?:[.,]\d+)?(?:\s|$))([^$\n]+?)(?<!\s|\\)\$/g;
const escapeHtmlText = (t: string) => t.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");

const SVG_NS = "http://www.w3.org/2000/svg";

function createFilePillIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  for (const [k, v] of [["width", "11"], ["height", "11"], ["viewBox", "0 0 24 24"], ["fill", "none"], ["stroke", "currentColor"], ["stroke-width", "2"], ["stroke-linecap", "round"], ["stroke-linejoin", "round"], ["aria-hidden", "true"], ["class", "shrink-0 text-[var(--accent)]/80"]]) svg.setAttribute(k, v);
  for (const d of ["M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z", "M14 2v4a2 2 0 0 0 2 2h4"]) {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", d);
    svg.append(path);
  }
  return svg;
}

function resolveSessionRelative(raw: string, baseDir?: string | null): string | undefined {
  let decoded: string;
  try { decoded = decodeURIComponent(raw); } catch { return undefined; }
  const rel = safeRelativeSessionPath(decoded);
  if (!rel) return undefined;
  if (baseDir && !/^(?:workspace|outputs|inputs|artifacts)\//.test(rel) && !rel.startsWith(`${baseDir}/`)) {
    return safeRelativeSessionPath(`${baseDir}/${rel}`);
  }
  return rel;
}

export function resolveSessionFileHref(raw: string, sessionId?: string | null, baseDir?: string | null): { path: string; url: string } | undefined {
  if (!sessionId) return undefined;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.startsWith("#") || /^(?:https?:\/\/|mailto:|data:|blob:)/i.test(trimmed)) return undefined;
  const cut = trimmed.search(/[?#]/);
  const rawPath = cut >= 0 ? trimmed.slice(0, cut) : trimmed;
  const suffix = cut >= 0 ? trimmed.slice(cut) : "";
  const apiMatch = rawPath.match(/^\/?api\/sessions\/([^/]+)\/files\/(.+)$/i);
  if (apiMatch && apiMatch[1] !== sessionId) return undefined;
  const path = resolveSessionRelative(apiMatch ? apiMatch[2] : rawPath, baseDir);
  return path ? { path, url: `${sessionFileUrl(sessionId, path)}${suffix}` } : undefined;
}

export function parseMarkdown(markdown: string, sessionId?: string | null, baseDir?: string | null) {
  const images = new Set<string>();
  const refs = new Set<string>();
  const raw = marked.parse(markdown || "", { async: false });
  const fragment = DOMPurify.sanitize(typeof raw === "string" ? raw : "", {
    USE_PROFILES: { html: true }, ADD_ATTR: ["target", "rel"], FORBID_ATTR: ["data-session-file", "data-session-image"], RETURN_DOM_FRAGMENT: true,
  });
  if (!fragment) return { html: "", images, refs };
  const template = document.createElement("template");
  template.content.append(fragment);
  template.content.querySelectorAll("table").forEach((table) => {
    const wrapper = document.createElement("div");
    wrapper.className = "kageha-table-scroll overflow-x-auto";
    table.replaceWith(wrapper);
    wrapper.append(table);
  });
  template.content.querySelectorAll<HTMLAnchorElement>("a[href]").forEach((a) => {
    const href = a.getAttribute("href")?.trim() ?? "";
    if (/^https?:\/\//i.test(href)) {
      a.setAttribute("target", "_blank");
      a.setAttribute("rel", "noopener noreferrer");
      return;
    }
    const resolved = resolveSessionFileHref(href, sessionId, baseDir);
    if (resolved) {
      a.setAttribute("href", resolved.url);
      a.dataset.sessionFile = resolved.path;
      refs.add(resolved.path);
      if (!a.querySelector("img")) a.prepend(createFilePillIcon());
    }
  });
  template.content.querySelectorAll<HTMLImageElement>("img[src]").forEach((img) => {
    const resolved = resolveSessionFileHref(img.getAttribute("src") ?? "", sessionId, baseDir);
    if (resolved) {
      img.setAttribute("src", resolved.url);
      if (classifyMediaKind(resolved.path) === "image") {
        img.dataset.sessionImage = resolved.path;
        images.add(resolved.path);
        refs.add(resolved.path);
      }
    }
    if (!img.closest("a")) img.setAttribute("tabindex", "0");
  });
  if (sessionId) {
    template.content.querySelectorAll("code").forEach((code) => {
      if (code.closest("pre")) return;
      const text = code.textContent?.trim() ?? "";
      if (!text || text.includes("\n") || (!text.includes(".") && !text.includes("/"))) return;
      const resolved = resolveSessionFileHref(text, sessionId, baseDir);
      if (resolved) refs.add(resolved.path);
    });
  }
  return { html: template.innerHTML, images, refs };
}

function renderHtml(markdown: string, sessionId?: string | null, baseDir?: string | null): string {
  return parseMarkdown(markdown, sessionId, baseDir).html;
}

function wrapCodeBlock(pre: HTMLElement, code: Element) {
  const wrapper = document.createElement("div");
  wrapper.className = "kageha-codeblock";
  const head = document.createElement("div");
  head.className = "kageha-codeblock-head";
  const langSpan = document.createElement("span");
  langSpan.textContent = Array.from(code.classList).find((c) => c.startsWith("language-"))?.slice(9) ?? "code";
  const btn = Object.assign(document.createElement("button"), {
    type: "button", textContent: "Copy",
    className: "rounded px-1.5 py-0.5 text-[11px] font-sans text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]",
    onclick: () => { void navigator.clipboard?.writeText(code.textContent || ""); btn.textContent = "Copied ✓"; window.setTimeout(() => { btn.textContent = "Copy"; }, 1400); },
  });
  btn.setAttribute("data-copy-btn", "1");
  head.append(langSpan, btn);
  pre.parentNode?.insertBefore(wrapper, pre);
  wrapper.append(head, pre);
}

async function renderMermaidInto(
  mermaid: { render: (id: string, source: string) => Promise<{ svg: string }> },
  target: HTMLElement, source: string, isCancelled: () => boolean,
): Promise<boolean> {
  const { svg } = await mermaid.render(`mmd-${Math.random().toString(36).slice(2, 9)}`, source);
  if (isCancelled()) return false;
  const canvas = document.createElement("div");
  canvas.className = "overflow-x-auto";
  canvas.innerHTML = DOMPurify.sanitize(svg, { USE_PROFILES: { html: true, svg: true, svgFilters: true }, ADD_TAGS: ["foreignObject"], ADD_ATTR: ["dominant-baseline"], HTML_INTEGRATION_POINTS: { foreignobject: true } });
  const btn = document.createElement("button");
  btn.type = "button";
  btn.setAttribute("data-mermaid-zoom", "1");
  btn.setAttribute("aria-label", "Expand diagram");
  btn.title = "Expand diagram";
  btn.textContent = "Expand";
  btn.className = "absolute right-2.5 top-2.5 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)]/90 px-2 py-0.5 text-[11px] font-sans text-[var(--text-secondary)] opacity-75 transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] group-hover:opacity-100";
  target.replaceChildren(btn, canvas);
  return true;
}

function renderLatex(katex: { renderToString: (tex: string, opts: { displayMode: boolean; throwOnError: boolean }) => string }, block: Element) {
  if (block.querySelector("code, pre, .katex")) return;
  const raw = block.textContent?.trim() || "";
  if (raw.startsWith("$$") && raw.endsWith("$$") && raw.length > 4) {
    try { block.innerHTML = katex.renderToString(raw.slice(2, -2), { displayMode: true, throwOnError: false }); return; } catch { /* keep raw */ }
  }
  if (block.childNodes.length !== 1 || block.firstChild?.nodeType !== Node.TEXT_NODE) return;
  const content = block.firstChild.textContent || "";
  INLINE_MATH_RE.lastIndex = 0;
  if (!INLINE_MATH_RE.test(content)) return;
  INLINE_MATH_RE.lastIndex = 0;
  let last = 0;
  let out = "";
  let replaced = false;
  for (const m of content.matchAll(INLINE_MATH_RE)) {
    const idx = m.index ?? 0;
    out += escapeHtmlText(content.slice(last, idx));
    try { out += katex.renderToString(m[1], { displayMode: false, throwOnError: false }); replaced = true; } catch { out += escapeHtmlText(m[0]); }
    last = idx + m[0].length;
  }
  if (replaced) block.innerHTML = out + escapeHtmlText(content.slice(last));
}

export const Markdown = memo(function Markdown({
  text, streaming = false, sessionId, baseDir, onOpenFile, variant = "answer",
}: { text: string; streaming?: boolean; sessionId?: string | null; baseDir?: string | null; onOpenFile?: (path: string) => void; variant?: "answer" | "reasoning" }) {
  const containerRef = useRef<HTMLDivElement>(null);
  const hasMermaid = !streaming && text.includes("mermaid");
  const theme = useAppStore((s) => (hasMermaid ? s.theme : null));
  const streamingBlocks = useMemo(() => (streaming ? splitStreamingBlocks(text) : null), [streaming, text]);
  const html = useMemo(() => (streaming ? "" : renderHtml(text, sessionId, baseDir)), [streaming, text, sessionId, baseDir]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el || streaming) return;
    const blocks = Array.from(el.querySelectorAll("pre > code")).filter((c) => !c.classList.contains("language-mermaid"));
    if (!blocks.length) return;
    let cancelled = false;
    void loadHighlighter().then((hljs) => {
      if (cancelled) return;
      blocks.forEach((code) => {
        const pre = code.parentElement;
        if (!pre) return;
        if (!code.getAttribute("data-highlighted")) hljs.highlightElement(code as HTMLElement);
        if (!pre.parentElement?.classList.contains("kageha-codeblock")) wrapCodeBlock(pre, code);
      });
    });
    return () => { cancelled = true; };
  }, [html, streaming]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el || streaming) return;
    const codeNodes = Array.from(el.querySelectorAll<HTMLElement>("pre > code.language-mermaid"));
    const existing = Array.from(el.querySelectorAll<HTMLElement>("[data-mermaid-source]"));
    if (!codeNodes.length && !existing.length) return;
    let cancelled = false;
    void import("mermaid").then(async ({ default: mermaid }) => {
      if (cancelled) return;
      mermaid.initialize({ startOnLoad: false, theme: theme === "light" ? "default" : "dark", securityLevel: "strict" });
      for (const code of codeNodes) {
        if (cancelled) return;
        const pre = code.parentElement;
        const source = code.textContent || "";
        if (!pre || !source.trim()) continue;
        const wrapper = document.createElement("div");
        wrapper.setAttribute("data-mermaid-source", source);
        wrapper.className = "group relative my-3 cursor-zoom-in rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4";
        try {
          if (await renderMermaidInto(mermaid, wrapper, source, () => cancelled)) pre.replaceWith(wrapper);
        } catch (err) {
          if (!pre.nextElementSibling?.hasAttribute("data-mermaid-error")) {
            const note = document.createElement("p");
            note.setAttribute("data-mermaid-error", "1");
            note.className = "mt-1 text-[11px] text-[var(--warning)]";
            note.textContent = `Could not render Mermaid diagram: ${err instanceof Error ? err.message : "invalid syntax"}`;
            pre.insertAdjacentElement("afterend", note);
          }
        }
      }
      for (const wrapper of existing) {
        if (cancelled) return;
        const source = wrapper.getAttribute("data-mermaid-source") || "";
        if (!source.trim()) continue;
        try { await renderMermaidInto(mermaid, wrapper, source, () => cancelled); } catch { /* keep existing */ }
      }
    });
    return () => { cancelled = true; };
  }, [html, streaming, theme]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el || streaming || !text.includes("$")) return;
    let cancelled = false;
    void loadKatexWithStyles().then((katex) => {
      if (!cancelled && el) el.querySelectorAll("p, li").forEach((block) => renderLatex(katex.default, block));
    });
    return () => { cancelled = true; };
  }, [html, streaming, text]);

  const openImgLightbox = (img: HTMLImageElement) => {
    if (!img.src) return;
    useAppStore.getState().openLightbox({ src: img.src, alt: img.alt || "Image", downloadName: img.alt || undefined });
  };
  const handleClick = (event: React.MouseEvent<HTMLDivElement>) => {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.defaultPrevented) return;
    const anchor = event.target instanceof Element ? event.target.closest<HTMLAnchorElement>("a[href]") : null;
    if (anchor) {
      if (onOpenFile && anchor.dataset.sessionFile) { event.preventDefault(); onOpenFile(anchor.dataset.sessionFile); }
      return;
    }
    if (event.target instanceof HTMLImageElement && event.target.src) {
      event.preventDefault();
      openImgLightbox(event.target);
      return;
    }
    const mermaidSvg = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-mermaid-source]")?.querySelector("svg") : null;
    if (mermaidSvg) {
      event.preventDefault();
      const serialized = new XMLSerializer().serializeToString(mermaidSvg);
      const id = mermaidSvg.getAttribute("id");
      useAppStore.getState().openLightbox({
        src: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(serialized)}`,
        svg: id ? serialized.replaceAll(id, `${id}-lb`) : serialized,
        alt: "Mermaid diagram",
        downloadName: "diagram.svg",
      });
    }
  };
  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if ((event.key === "Enter" || event.key === " ") && event.target instanceof HTMLImageElement && event.target.tabIndex >= 0) {
      event.preventDefault();
      openImgLightbox(event.target);
    }
  };
  const handleErrorCapture = (event: React.SyntheticEvent<HTMLDivElement>) => {
    const img = event.target instanceof HTMLImageElement ? event.target : null;
    const path = img?.dataset.sessionImage;
    if (!img || !path) return;
    img.style.display = "none";
    if (img.nextElementSibling?.hasAttribute("data-broken-fallback")) return;
    const label = path.split("/").pop() || img.alt || path;
    const link = Object.assign(document.createElement("a"), {
      href: img.src, title: path, textContent: label,
      className: "inline-flex items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1 text-xs font-medium text-[var(--text)] no-underline hover:border-[var(--border-strong)]",
    });
    link.dataset.sessionFile = path;
    link.setAttribute("data-broken-fallback", "1");
    link.prepend(createFilePillIcon());
    img.insertAdjacentElement("afterend", link);
  };

  const cls = `kageha-prose ${variant === "reasoning" ? "[&_strong]:text-inherit [&_h1]:text-inherit [&_h2]:text-inherit [&_h3]:text-inherit" : ""}`;
  const style = { fontSize: variant === "reasoning" ? 13 : 14, color: variant === "reasoning" ? "var(--text-secondary)" : "var(--text)" };

  if (streaming && streamingBlocks) {
    return (
      <div ref={containerRef} className={cls} style={style} onClick={handleClick} onKeyDown={handleKeyDown} onErrorCapture={handleErrorCapture}>
        {streamingBlocks.map((block, index) => (
          <StreamingMarkdownBlock key={index} text={block} sessionId={sessionId} baseDir={baseDir} />
        ))}
      </div>
    );
  }

  return (
    <div
      ref={containerRef}
      className={cls}
      style={style}
      dangerouslySetInnerHTML={{ __html: html }}
      onClick={handleClick}
      onKeyDown={handleKeyDown}
      onErrorCapture={handleErrorCapture}
    />
  );
});

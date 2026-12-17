import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Download, ExternalLink, X, ZoomIn, ZoomOut } from "lucide-react";
import { useAppStore } from "../../store/appStore";

export function ImageLightbox() {
  const image = useAppStore((s) => s.lightboxImage);
  const closeLightbox = useAppStore((s) => s.closeLightbox);
  const [zoomed, setZoomed] = useState(false);
  const [svgScale, setSvgScale] = useState<number | null>(null);
  const [loadError, setLoadError] = useState(false);
  const closeBtnRef = useRef<HTMLButtonElement>(null);
  const svgHostRef = useRef<HTMLDivElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);

  // Replacing the embedded SVG on zoom discards the node being resized.
  const markup = useMemo(() => image?.svg ? { __html: image.svg } : undefined, [image?.svg]);
  const close = useCallback(() => {
    setZoomed(false);
    setSvgScale(null);
    closeLightbox();
  }, [closeLightbox]);

  const stepSvgZoom = (delta: number) =>
    setSvgScale((s) => Math.min(4, Math.max(0.5, Number(((s ?? 1) + delta).toFixed(2)))));

  useEffect(() => {
    if (!image) return;
    previousFocusRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setZoomed(false);
    setSvgScale(null);
    setLoadError(false);
    closeBtnRef.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        close();
      } else if (image.svg && (event.key === "+" || event.key === "=")) {
        event.preventDefault();
        stepSvgZoom(0.25);
      } else if (image.svg && event.key === "-") {
        event.preventDefault();
        stepSvgZoom(-0.25);
      } else if (image.svg && event.key === "0") {
        event.preventDefault();
        setSvgScale(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      previousFocusRef.current?.focus();
    };
  }, [image, close]);

  useEffect(() => {
    const svg = svgHostRef.current?.querySelector("svg");
    if (!svg) return;
    svg.style.maxWidth = "none";
    if (svgScale === null) {
      svg.style.width = "100%";
      svg.style.height = "100%";
      return;
    }
    const vb = svg.getAttribute("viewBox")?.trim().split(/[\s,]+/).map(Number);
    const w = vb && vb.length === 4 && vb[2] > 0 ? vb[2] : 960;
    const h = vb && vb.length === 4 && vb[3] > 0 ? vb[3] : 540;
    svg.style.width = `${Math.round(w * svgScale)}px`;
    svg.style.height = `${Math.round(h * svgScale)}px`;
  }, [image?.svg, svgScale]);

  if (!image) return null;

  const title = image.downloadName || image.alt || "Image preview";
  const canOpenTab = !image.src.startsWith("data:");
  const isSvg = Boolean(image.svg);
  const isExpanded = isSvg ? svgScale !== null : zoomed;

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={title}
      className="fixed inset-0 z-50 flex flex-col bg-[var(--bg)]/95 text-[var(--text)] backdrop-blur-sm"
      onClick={close}
    >
      <header
        className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-4 py-2.5"
        onClick={(e) => e.stopPropagation()}
      >
        <p className="min-w-0 truncate text-control font-medium text-[var(--text)]" title={title}>
          {title}
        </p>
        <div className="flex shrink-0 items-center gap-1.5">
          {isSvg ? (
            <>
              <button
                type="button"
                onClick={() => stepSvgZoom(-0.25)}
                title="Zoom out (-)"
                aria-label="Zoom out"
                className="inline-flex items-center rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1 text-control text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
              >
                <ZoomOut size={14} />
              </button>
              <button
                type="button"
                onClick={() => setSvgScale((s) => (s === null ? 1 : null))}
                title={svgScale === null ? "Actual size (100%)" : "Fit to screen (0)"}
                aria-label={svgScale === null ? "Actual size" : "Fit to screen"}
                className="inline-flex min-w-[3.4rem] items-center justify-center rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1 text-control text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
              >
                {svgScale === null ? "Fit" : `${Math.round(svgScale * 100)}%`}
              </button>
              <button
                type="button"
                onClick={() => stepSvgZoom(0.25)}
                title="Zoom in (+)"
                aria-label="Zoom in"
                className="inline-flex items-center rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-1 text-control text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
              >
                <ZoomIn size={14} />
              </button>
            </>
          ) : !loadError && (
            <button
              type="button"
              onClick={() => setZoomed((z) => !z)}
              title={zoomed ? "Fit to screen" : "Actual size"}
              aria-label={zoomed ? "Fit to screen" : "Actual size"}
              className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-control text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
            >
              {zoomed ? <ZoomOut size={14} /> : <ZoomIn size={14} />}
              <span className="hidden sm:inline">{zoomed ? "Fit" : "100%"}</span>
            </button>
          )}
          {canOpenTab && (
            <a
              href={image.src}
              target="_blank"
              rel="noopener noreferrer"
              title="Open in new tab" aria-label="Open in new tab"
              className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-control text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
            >
              <ExternalLink size={14} />
              <span className="hidden sm:inline">Open in new tab</span>
            </a>
          )}
          <a
            href={image.src}
            download={image.downloadName || true}
            title="Download image" aria-label="Download image"
            className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--surface)] px-2.5 py-1 text-control text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
          >
            <Download size={14} />
            <span className="hidden sm:inline">Download</span>
          </a>
          <button
            ref={closeBtnRef}
            type="button"
            onClick={close}
            aria-label="Close fullscreen preview"
            title="Close (Esc)"
            className="ml-1 flex h-7 w-7 items-center justify-center rounded-md border border-[var(--border)] bg-[var(--surface)] text-[var(--text)] transition hover:bg-[var(--surface-hover)]"
          >
            <X size={15} />
          </button>
        </div>
      </header>

      <div
        onWheel={(e) => {
          if (!isSvg || (!e.ctrlKey && !e.metaKey)) return;
          e.preventDefault();
          stepSvgZoom(e.deltaY < 0 ? 0.25 : -0.25);
        }}
        className={`flex min-h-0 flex-1 p-4 ${
          isExpanded ? "overflow-auto" : "items-center justify-center overflow-hidden"
        }`}
      >
        {image.svg ? (
          <div
            ref={svgHostRef}
            onClick={(e) => e.stopPropagation()}
            className={`rounded-xl border border-[var(--border)] bg-[var(--surface)] p-6 shadow-2xl ${
              svgScale === null ? "flex h-full w-full items-center justify-center" : "m-auto w-max"
            }`}
            dangerouslySetInnerHTML={markup}
          />
        ) : loadError ? (
          <div
            onClick={(e) => e.stopPropagation()}
            className="rounded-xl border border-[var(--border)] bg-[var(--surface)] px-5 py-4 text-center text-control text-[var(--text-secondary)]"
          >
            Could not load this image preview.
          </div>
        ) : (
          <img
            src={image.src}
            alt={image.alt || title}
            onError={() => setLoadError(true)}
            onClick={(e) => {
              e.stopPropagation();
              setZoomed((z) => !z);
            }}
            className={
              zoomed
                ? "m-auto h-auto max-w-none cursor-zoom-out rounded-md shadow-2xl"
                : "max-h-full max-w-full cursor-zoom-in rounded-md object-contain shadow-2xl"
            }
          />
        )}
      </div>
    </div>
  );
}

import { useEffect, useLayoutEffect, useRef } from "react";
import type { CanvasHTMLAttributes, RefCallback } from "react";
import { browserFrames } from "../lib/browserFrames";

interface Props extends CanvasHTMLAttributes<HTMLCanvasElement> {
  source: string;
  binding: string;
  surfaceRef: RefCallback<HTMLCanvasElement>;
  onFrame: () => void;
  onFailure: () => void;
  onStreamEnd?: () => void;
  onPaint?: () => void;
}

/** Keep decoded pixels while reconnecting; discard them only for a new target. */
export function BrowserLiveSurface({ source, binding, surfaceRef, onFrame, onFailure, onStreamEnd, onPaint, ...props }: Props) {
  const canvas = useRef<HTMLCanvasElement | null>(null);
  const contextRef = useRef<{ node: HTMLCanvasElement; ctx: CanvasRenderingContext2D } | null>(null);
  const callbacks = useRef({ onFrame, onFailure, onStreamEnd, onPaint });
  const target = useRef({ source, binding });
  callbacks.current = { onFrame, onFailure, onStreamEnd, onPaint };
  target.current = { source, binding };
  // Source retries retain pixels; a different target must never inherit them.
  useLayoutEffect(() => {
    if (canvas.current) { canvas.current.width = 1; canvas.current.height = 1; }
  }, [binding]);

  useEffect(() => {
    if (!source) return;
    const controller = new AbortController();
    let active = true;
    void (async () => {
      try {
        const response = await fetch(source, { signal: controller.signal, cache: "no-store" });
        if (!response.ok || !response.body) throw new Error("Browser preview unavailable");
        let first = true;
        let pendingBytes: Uint8Array | null = null;
        let streamDone = false;
        let streamError: unknown = null;
        let notify: (() => void) | null = null;
        const wake = () => {
          const resolve = notify;
          notify = null;
          resolve?.();
        };
        const pump = (async () => {
          try {
            for await (const bytes of browserFrames(response.body!)) {
              if (!active) return;
              // Keep only the newest undecoded frame so backlog never adds input-to-glass lag.
              pendingBytes = bytes;
              wake();
            }
          } catch (err) {
            streamError = err;
          } finally {
            streamDone = true;
            wake();
          }
        })();
        while (active) {
          const bytes = pendingBytes;
          if (!bytes) {
            if (streamDone) break;
            await new Promise<void>(resolve => { notify = resolve; });
            continue;
          }
          pendingBytes = null;
          const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/jpeg" }));
          try {
            if (!active || target.current.binding !== binding || target.current.source !== source || !canvas.current) return;
            const node = canvas.current;
            const resized = node.width !== bitmap.width || node.height !== bitmap.height;
            let context = contextRef.current?.node === node ? contextRef.current.ctx : null;
            if (!context) {
              context = node.getContext("2d", { alpha: false, desynchronized: true });
              if (!context) throw new Error("Browser preview drawing unavailable");
              contextRef.current = { node, ctx: context };
            }
            // Decode first, then resize and draw in one task. A resize never
            // presents a cleared canvas between asynchronous frame decodes.
            if (resized) { node.width = bitmap.width; node.height = bitmap.height; }
            context.drawImage(bitmap, 0, 0);
            callbacks.current.onPaint?.();
            if (first || resized) callbacks.current.onFrame();
            first = false;
          } finally { bitmap.close(); }
        }
        await pump;
        if (streamError) throw streamError;
        if (active) {
          if (callbacks.current.onStreamEnd) callbacks.current.onStreamEnd();
          else callbacks.current.onFailure();
        }
      } catch (err) {
        if (active) {
          if (callbacks.current.onStreamEnd && err instanceof Error && err.message === "Browser preview connection ended") {
            callbacks.current.onStreamEnd();
          } else {
            callbacks.current.onFailure();
          }
        }
      }
    })();
    return () => { active = false; controller.abort(); };
  }, [source, binding]);
  return <canvas {...props} data-stream-source={source} ref={node => { canvas.current = node; surfaceRef(node); }} />;
}

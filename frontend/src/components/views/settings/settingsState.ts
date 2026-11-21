import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../../../lib/api";

export type Row = Record<string, unknown>;
export { INPUT_CLS as inputClass } from "../viewPrimitives";

export function object(value: unknown): Row {
  return value !== null && typeof value === "object" && !Array.isArray(value) ? value as Row : {};
}
export function rows(value: unknown): Row[] {
  return Array.isArray(value) ? value.map(object) : [];
}
export function text(value: unknown, fallback = ""): string {
  return typeof value === "string" ? value : fallback;
}
export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : "Request failed. Try again.";
}
export function send<T = Row>(method: "POST" | "PUT" | "PATCH" | "DELETE", path: string, body?: unknown) {
  return api.json<T>(path, { method, ...(body !== undefined ? { body: JSON.stringify(body) } : {}) });
}
export function post<T = Row>(path: string, body: unknown = {}) {
  return send<T>("POST", path, body);
}

// Only load on mount or explicit refresh; stale requests cannot overwrite newer results.
export function useResource<T>(load: () => Promise<T>) {
  const [data, setData] = useState<T | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const sequence = useRef(0);
  const invalidate = useCallback(() => { sequence.current++; }, []);
  const refresh = useCallback(async () => {
    const request = ++sequence.current;
    setLoading(true);
    setError("");
    try {
      const result = await load();
      if (request === sequence.current) setData(result);
    } catch (cause) {
      if (request === sequence.current) setError(errorMessage(cause));
    } finally {
      if (request === sequence.current) setLoading(false);
    }
  }, [load]);
  useEffect(() => {
    // Defer mount loading; manual refreshes still update their state immediately.
    let disposed = false;
    void Promise.resolve().then(() => { if (!disposed) void refresh(); });
    return () => { disposed = true; invalidate(); };
  }, [refresh, invalidate]);
  return { data, loading, error, refresh };
}

export function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const locked = useRef(false);
  const run = async (action: () => Promise<void>, success = "Settings saved.") => {
    if (locked.current) return;
    locked.current = true;
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await action();
      setMessage(success);
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      locked.current = false;
      setBusy(false);
    }
  };
  return { busy, error, message, run };
}

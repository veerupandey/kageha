import { useEffect, useId, useRef, useState } from "react";
import { api } from "../../api/client";
import { Icon } from "../../lib/icons";

type Target = { turn: string; kind: "task" | "question" | "result"; item?: string };
type Destination = { channel: string; binding: string; label: string; detail: string };
type Receipt = {
  id: string; kind: Target["kind"]; item: string; channel: string; label: string; detail: string;
  state: "pending" | "sent" | "delivered" | "uncertain" | "failed";
};
type Handoffs = { destinations: Destination[]; handoffs: Receipt[]; link_available: boolean };

const receiptLabel: Record<Receipt["state"], string> = {
  pending: "Queued", sent: "Sent", delivered: "Delivered", uncertain: "Delivery unknown", failed: "Couldn’t send",
};
const guidance: Record<Target["kind"], string> = {
  task: "Send a private link to this task.",
  question: "Send a private link to the waiting question. Reply there to answer and get a link when the result is ready.",
  result: "Send a private link to this saved result. Reply there to request a revision and get the new result link.",
};

export function TaskHandoff({ session, target, openChannels }: {
  session: string; target: Target; openChannels: () => void;
}) {
  const title = useId();
  const dialog = useRef<HTMLDialogElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const writing = useRef(false);
  const [visible, setVisible] = useState(false);
  const [data, setData] = useState<Handoffs>();
  const [selected, setSelected] = useState<Destination>();
  const [error, setError] = useState("");
  const [sending, setSending] = useState(false);
  const [reload, setReload] = useState(0);
  const path = `/api/sessions/${encodeURIComponent(session)}/handoff`;
  const query = new URLSearchParams({ turn: target.turn });
  const readPath = `${path}?${query}`;
  const receipts = data?.handoffs.filter(receipt =>
    receipt.kind === target.kind && receipt.item === (target.item ?? "")) ?? [];
  const recheck = receipts.some(receipt => receipt.state === "pending" ||
    (receipt.state === "sent" && ["imessage", "whatsapp"].includes(receipt.channel)) ||
    receipt.state === "uncertain");

  useEffect(() => {
    if (!visible) return;
    const controller = new AbortController();
    void api<Handoffs>(readPath, { signal: controller.signal, cache: "no-store" }).then(result => {
      if (!controller.signal.aborted) setData(result);
    }).catch(() => {
      if (!controller.signal.aborted) setError("Couldn’t load private destinations.");
    });
    return () => controller.abort();
  }, [visible, readPath, reload]);

  useEffect(() => {
    if (!visible || !recheck) return;
    const controller = new AbortController();
    let timer: number;
    async function check() {
      try {
        const { handoffs } = await api<Pick<Handoffs, "handoffs">>(readPath + "&receipts=1",
          { signal: controller.signal, cache: "no-store" });
        if (!controller.signal.aborted) setData(previous => previous && { ...previous, handoffs });
      } catch {
        // Keep the last recorded provider state if a refresh is unavailable.
      }
      if (!controller.signal.aborted) timer = window.setTimeout(check, 3000);
    }
    timer = window.setTimeout(check, 1200);
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [visible, readPath, recheck]);

  function show() {
    setError("");
    setSelected(undefined);
    setVisible(true);
    dialog.current?.showModal();
  }

  async function send() {
    if (!selected || writing.current) return;
    writing.current = true;
    setSending(true);
    setError("");
    try {
      const { handoffs } = await api<Pick<Handoffs, "handoffs">>(path, {
        method: "POST",
        signal: AbortSignal.timeout(12_000),
        body: JSON.stringify({ target, channel: selected.channel, binding: selected.binding }),
      });
      setData(previous => previous && { ...previous, handoffs });
      setSelected(undefined);
    } catch (reason) {
      setError(reason instanceof DOMException && reason.name === "TimeoutError"
        ? "Couldn’t confirm the request. Check the latest status and try again." : reason instanceof Error
          ? reason.message : "Couldn’t send the private link.");
      setSelected(undefined);
      setReload(value => value + 1);
    } finally {
      setSending(false);
      writing.current = false;
    }
  }

  return (
    <div className="ka-task-handoff">
      <button type="button" ref={trigger} className="ka-task-handoff-trigger" onClick={show} aria-haspopup="dialog">
        Continue in… <Icon.Forward size={13} />
      </button>
      {receipts[0] && <span className="ka-task-handoff-latest">{receipts[0].label} · {receiptLabel[receipts[0].state]}</span>}
      <dialog ref={dialog} className="ka-task-handoff-dialog" aria-labelledby={title}
        onClose={() => { setVisible(false); trigger.current?.focus(); }}>
        <div className="ka-task-handoff-title">
          <h2 id={title}>Continue in another channel</h2>
          <button type="button" className="ka-task-handoff-close" aria-label="Close destinations" onClick={() => dialog.current?.close()}>
            <Icon.Close size={18} />
          </button>
        </div>
        <p>{guidance[target.kind]}</p>
        {error && <p role="alert" className="ka-task-handoff-error">{error}</p>}
        {!data && !error && <p role="status">Looking up paired destinations…</p>}
        {!data && error && <button className="ka-task-summary-action" type="button"
          onClick={() => { setError(""); setReload(value => value + 1); }}>Try again</button>}
        {data && selected ? (
          <div className="ka-task-handoff-confirm">
            <strong>{selected.label}</strong>
            <span>{selected.detail}</span>
            <div>
              <button type="button" className="ka-task-summary-action" disabled={sending}
                onClick={() => setSelected(undefined)}>Back</button>
              <button type="button" className="ka-task-summary-action ka-task-handoff-send" disabled={sending}
                onClick={() => void send()}>{sending ? "Sending…" : "Send private link"}</button>
            </div>
          </div>
        ) : data?.destinations.length ? (
          <ul className="ka-task-handoff-destinations">
            {data.destinations.map(destination => (
              <li key={destination.channel + destination.binding}>
                <button type="button" onClick={() => setSelected(destination)}>
                  <span><strong>{destination.label}</strong><small>{destination.detail}</small></span>
                  <Icon.Forward size={15} />
                </button>
              </li>
            ))}
          </ul>
        ) : data ? (
          <div className="ka-task-handoff-empty">
            <p>{data.link_available ? "Pair a private destination to continue from another device."
              : "A private HTTPS workspace address is needed to send a task link."}</p>
            <button type="button" className="ka-task-summary-action"
              onClick={() => { dialog.current?.close(); openChannels(); }}>Open channel settings</button>
          </div>
        ) : null}
        {receipts.length > 0 && (
          <ul className="ka-task-handoff-receipts" aria-label="Handoff status" aria-live="polite">
            {receipts.map(receipt => <li key={receipt.id}>
              <span>{receipt.label}{receipts.some(other => other.id !== receipt.id && other.channel === receipt.channel)
                ? <small>{receipt.detail}</small> : null}</span>
              <span data-state={receipt.state}>{receiptLabel[receipt.state]}</span>
            </li>)}
          </ul>
        )}
      </dialog>
    </div>
  );
}

import { useCallback, useEffect, useState } from "react";

type GmailAccount = { id: string; email: string; send_enabled: boolean };
export type EmailCommandStatus = {
  state: "unconfigured" | "paused" | "enabled" | "reconnect";
  owner?: string;
  mailbox?: string;
  mailbox_email?: string;
  last_checked?: number | null;
  error?: string | null;
  pending?: number;
  held?: number;
  separate_workspace?: boolean;
  accounts: GmailAccount[];
};
type Change = { op: "configure"; owner: string; mailbox: string } | { op: "enable" | "pause" };

export function EmailCommandSettings({ request, workspaceUrl, personal = false }: {
  request: (change?: Change) => Promise<EmailCommandStatus>;
  workspaceUrl?: string;
  personal?: boolean;
}) {
  const [status, setStatus] = useState<EmailCommandStatus>();
  const [owner, setOwner] = useState("");
  const [mailbox, setMailbox] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [setup, setSetup] = useState(false);
  const refresh = useCallback(async (change?: Change) => {
    setBusy(true);
    setError("");
    try {
      const result = await request(change);
      setStatus(result);
      setOwner(result.owner ?? "");
      setMailbox(result.mailbox ?? "");
      if (change?.op === "configure") setSetup(false);
    } catch (info) {
      setError(info instanceof Error ? info.message : String(info));
    } finally {
      setBusy(false);
    }
  }, [request]);
  useEffect(() => { void refresh(); }, [refresh]);
  const className = personal ? "email-command-settings" : "space-y-3 border-t border-line pt-4 text-sm";
  const btn = personal ? "secondary" : "rounded-lg border border-line px-3 py-2 text-xs font-medium text-ink disabled:opacity-50";
  const input = personal ? undefined : "ml-2 rounded border border-line bg-surface px-2 py-1";
  const choice = setup || status?.state === "unconfigured" || status?.state === "reconnect";
  const mayConfigure = status?.accounts.some(item => item.id === mailbox && item.send_enabled) && owner && mailbox !== owner;
  return <section className={className} aria-label="Email commands">
    <h3 className={personal ? undefined : "font-medium text-ink"}>Email commands</h3>
    {status && <p aria-live="polite">{{
      unconfigured: "Connect a dedicated Gmail mailbox for this workspace.",
      paused: "Email commands are paused.",
      enabled: "Email commands are enabled.",
      reconnect: "Reconnect the Gmail accounts, then save the pairing again.",
    }[status.state]}</p>}
    {status?.mailbox_email && <p>Email Kageha at <strong>{status.mailbox_email}</strong>.</p>}
    {status?.last_checked && <p>Last checked {new Date(status.last_checked * 1000).toLocaleString()}{status.pending ? ` · ${status.pending} pending` : ""}</p>}
    {!!status?.held && <p>{status.held} held or skipped</p>}
    {status?.error && <p role="status">{status.error}</p>}
    {choice && status && <>
      <p>Choose your Gmail and a separate Kageha Gmail with send access. Kageha checks matching messages in your Sent folder.</p>
      {workspaceUrl && !status.separate_workspace && <a href={workspaceUrl}>Open home workspace to connect Gmail</a>}
      <div className={personal ? "row" : "flex flex-wrap gap-3"}>
        <label>Your Gmail
          <select className={input} value={owner} onChange={e => setOwner(e.target.value)} disabled={busy}>
            <option value="">Choose Gmail</option>
            {status.accounts.map(item => <option key={item.id} value={item.id}>{item.email}</option>)}
          </select>
        </label>
        <label>Kageha mailbox
          <select className={input} value={mailbox} onChange={e => setMailbox(e.target.value)} disabled={busy}>
            <option value="">Choose mailbox</option>
            {status.accounts.filter(item => item.id !== owner && item.send_enabled)
              .map(item => <option key={item.id} value={item.id}>{item.email}</option>)}
          </select>
        </label>
        <button className={btn} type="button" disabled={!mayConfigure || busy}
          onClick={() => void refresh({ op: "configure", owner, mailbox })}>Save mailbox pairing</button>
      </div>
    </>}
    <div className={personal ? "row" : "flex flex-wrap gap-2"}>
      {status?.state === "enabled" && <button className={btn} type="button" disabled={busy}
        onClick={() => void refresh({ op: "pause" })}>Pause email commands</button>}
      {status?.state === "reconnect" && <button className={btn} type="button" disabled={busy}
        onClick={() => void refresh({ op: "pause" })}>Pause current receiver</button>}
      {status?.state === "paused" && <>
        <button className={btn} type="button" disabled={busy}
          onClick={() => void refresh({ op: "enable" })}>Enable email commands</button>
        <button className={btn} type="button" disabled={busy} onClick={() => setSetup(value => !value)}>Change pairing</button>
      </>}
      <button className={btn} type="button" disabled={busy} onClick={() => void refresh()}>Refresh status</button>
    </div>
    {error && <p role="alert">{error}</p>}
  </section>;
}

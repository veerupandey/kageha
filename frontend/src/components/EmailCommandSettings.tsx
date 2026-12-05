import { useCallback, useEffect, useState } from "react";
import { Icon } from "../lib/icons";
import { gmailAccessChanged } from "./GmailAccessAction";

type GmailAccount = { id: string; email: string; send_enabled: boolean };
type Connection = { id?: string; email: string | null; pending: boolean };
export type GmailRole = "owner" | "mailbox";
type AccountSignIn = {
  accounts: Connection[];
  disabled: boolean;
  connect: (role: GmailRole, accountId?: string, allowSending?: boolean) => void;
};
export type EmailCommandStatus = {
  state: "unconfigured" | "paused" | "enabled" | "reconnect";
  owner?: string;
  owner_email?: string;
  mailbox?: string;
  mailbox_email?: string;
  last_checked?: number | null;
  error?: string | null;
  pending?: number;
  held?: number;
  recent_holds?: Array<{ id: string; received_at: number; reason: string }>;
  separate_workspace?: boolean;
  accounts: GmailAccount[];
};
type Change = { op: "configure"; owner: string; mailbox: string } | { op: "enable" | "pause" };

export function EmailCommandSettings({ request, workspaceUrl, personal = false, signIn, onStatus }: {
  request: (change?: Change) => Promise<EmailCommandStatus>;
  workspaceUrl?: string;
  personal?: boolean;
  signIn?: AccountSignIn;
  onStatus?: (status: EmailCommandStatus) => void;
}) {
  const [status, setStatus] = useState<EmailCommandStatus>();
  const [ownerChoice, setOwner] = useState<string>();
  const [mailboxChoice, setMailbox] = useState<string>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [setup, setSetup] = useState(false);
  const [pausedForReconnect, setPausedForReconnect] = useState(false);
  const refresh = useCallback(async (change?: Change) => {
    setBusy(true);
    setError("");
    try {
      const result = await request(change);
      setStatus(result);
      onStatus?.(result);
      if (change?.op === "configure") {
        setOwner(undefined);
        setMailbox(undefined);
        setSetup(false);
      }
      if (change?.op || result.state !== "reconnect") setPausedForReconnect(change?.op === "pause" && result.state === "reconnect");
    } catch (info) {
      setError(info instanceof Error ? info.message : String(info));
    } finally {
      setBusy(false);
    }
  }, [request, onStatus]);
  useEffect(() => { void refresh(); }, [refresh]);
  const signsInHere = !!signIn;
  useEffect(() => {
    if (!signsInHere) return;
    const onChange = () => void refresh();
    window.addEventListener(gmailAccessChanged, onChange);
    return () => window.removeEventListener(gmailAccessChanged, onChange);
  }, [refresh, signsInHere]);
  const className = personal ? "email-command-settings" : "space-y-3 border-t border-line pt-4 text-sm";
  const btn = personal ? "secondary" : "rounded-lg border border-line bg-canvas px-3 py-2 text-xs font-medium text-ink hover:bg-surface-hover disabled:opacity-50";
  const input = personal ? undefined : "ml-2 rounded border border-line bg-surface px-2 py-1";
  const choice = setup || status?.state === "unconfigured" || status?.state === "reconnect";
  const verified = status?.accounts ?? [];
  const primaryOwner = signIn && status?.mailbox !== "gmail" && signIn.accounts.some(item => item.id === "gmail" && item.email);
  const owner = ownerChoice ?? status?.owner ?? (primaryOwner ? "gmail" : "");
  const mailboxCandidates = verified.filter(item => item.id !== owner);
  const loneMailbox = mailboxCandidates.length === 1 ? mailboxCandidates[0] : undefined;
  const mailbox = mailboxChoice ?? status?.mailbox ?? (signIn && (owner || loneMailbox?.id !== "gmail") ? loneMailbox?.id : undefined) ?? "";
  const mayConfigure = verified.some(item => item.id === owner) &&
    verified.some(item => item.id === mailbox && item.send_enabled) && mailbox !== owner;
  const mustPause = status?.state === "reconnect" && !pausedForReconnect;
  return <section className={signIn ? "space-y-3 text-sm" : className} aria-label={signIn ? "Gmail accounts for email commands" : "Email commands"}>
    <h3 className={personal ? undefined : "font-medium text-ink"}>{signIn ? "Gmail for briefings and email commands" : "Email commands"}</h3>
    {signIn && status && <div className="divide-y divide-line overflow-hidden rounded-xl border border-line bg-surface">
      {[{ id: owner, kind: "owner" as const, name: "Your Gmail", description: "Receives briefings and verifies commands you email to Kageha.",
        icon: Icon.Mail, savedEmail: status.owner_email, other: mailbox, setChoice: setOwner },
      { id: mailbox, kind: "mailbox" as const, name: "Kageha mailbox", description: "Sends briefings and replies on Kageha’s behalf.",
        icon: Icon.Send, savedEmail: status.mailbox_email, other: owner, setChoice: setMailbox }].map(role => {
        const isMailbox = role.kind === "mailbox";
        const selected = signIn.accounts.find(item => item.id === role.id);
        const ready = verified.find(item => item.id === role.id);
        const sendingNeeded = !!(isMailbox && ready && !ready.send_enabled);
        const pending = !!selected?.pending;
        const savedId = isMailbox ? status.mailbox : status.owner;
        const address = ready?.email || selected?.email || (role.id === savedId ? role.savedEmail : null);
        const options = verified.filter(item => item.id !== role.other);
        const usePrimary = !isMailbox && role.other !== "gmail" && signIn.accounts.some(item => item.id === "gmail" && !item.email);
        const action = sendingNeeded ? "Allow Kageha mailbox to send" : `${address || (role.id && !ready) ? "Reconnect" : "Connect"} ${isMailbox ? "Kageha mailbox" : "your Gmail"}`;
        const connectionStatus = pending ? "Waiting for Google" : sendingNeeded ? "Sending permission needed" :
          ready ? "Connected" : address || role.id ? "Reconnect needed" : "Not connected";
        return <div key={role.kind} role="group" aria-label={role.name} className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-2 p-3 sm:p-4">
          <span className="mt-0.5 flex h-8 w-8 items-center justify-center rounded-lg bg-canvas text-accent" aria-hidden="true"><role.icon size={16} /></span>
          <div className="min-w-0 space-y-2">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
              <h4 className="font-medium text-ink">{role.name}</h4>
              <span className={`text-xs font-medium ${ready && !sendingNeeded ? "text-success" : address || sendingNeeded || pending ? "text-warn" : "text-muted"}`}>{connectionStatus}</span>
            </div>
            {address && <p className="break-all text-xs text-ink">{address}</p>}
            <p className="text-xs leading-relaxed text-muted">{role.description}</p>
            {pending && <p className="text-xs text-muted">Finish sign-in in the Google window.</p>}
            <div className="flex flex-wrap items-center gap-2">
              {choice && options.length > 0 && (status.state === "unconfigured" || !ready || options.length > 1) && <select aria-label={`${role.name} account`} value={role.id}
                className="min-w-0 max-w-full truncate rounded-lg border border-line bg-canvas px-2 py-2 text-xs text-ink"
                disabled={busy || signIn.disabled} onChange={event => role.setChoice(event.target.value)}>
                <option value="">Choose a connected account</option>
                {role.id && !ready && <option value={role.id}>{address ?? "Previously paired account"}</option>}
                {options.map(item => <option key={item.id} value={item.id}>{item.email}</option>)}
              </select>}
              {!pending && (!ready || sendingNeeded) && <button type="button" className={btn}
                disabled={busy || signIn.disabled} onClick={() => signIn.connect(role.kind, role.id || (usePrimary ? "gmail" : undefined), sendingNeeded)}>{action}</button>}
            </div>
          </div>
        </div>;
      })}
    </div>}
    {signIn && !status && !error && <p className="text-xs text-muted" role="status">Checking Gmail connections…</p>}
    {status && <p aria-live="polite">{{
      unconfigured: signIn ? "Connect both accounts to set up email delivery." : "Connect a dedicated Gmail mailbox for this workspace.",
      paused: "Email commands are paused.",
      enabled: "Email commands are enabled.",
      reconnect: signIn ? (mayConfigure ? (pausedForReconnect ? "The receiver is paused. Save the mailbox pairing to continue." : "Pause the current receiver, then save the mailbox pairing again.") : "Reconnect any account marked above, then save the mailbox pairing.") : "Reconnect the Gmail accounts, then save the pairing again.",
    }[status.state]}</p>}
    {!signIn && status?.mailbox_email && <p>Email Kageha at <strong>{status.mailbox_email}</strong>.</p>}
    {status?.last_checked && <p>Last checked {new Date(status.last_checked * 1000).toLocaleString()}{status.pending ? ` · ${status.pending} pending` : ""}</p>}
    {!!status?.held && <p>{status.held} held or skipped</p>}
    {!!status?.recent_holds?.length && <details>
      <summary>Recent email holds</summary>
      <ul className="space-y-1">
        {status.recent_holds.map(hold => <li key={hold.id}>
          <time dateTime={new Date(hold.received_at * 1000).toISOString()}>{new Date(hold.received_at * 1000).toLocaleString()}</time>
          {" · "}{hold.reason}
        </li>)}
      </ul>
    </details>}
    {status?.error && <p role="status">{status.error}</p>}
    {choice && status && !signIn && <>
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
      {signIn && choice && <button type="button" className={btn} disabled={!mayConfigure || mustPause || busy || signIn.disabled}
        onClick={() => void refresh({ op: "configure", owner, mailbox })}>Save mailbox pairing</button>}
      {status?.state === "enabled" && <button className={btn} type="button" disabled={busy}
        onClick={() => void refresh({ op: "pause" })}>Pause email commands</button>}
      {mustPause && (!signIn || mayConfigure) && <button className={btn} type="button" disabled={busy || signIn?.disabled}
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

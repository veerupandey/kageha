import { IntegrationPanel } from "./IntegrationPanel";
import { useCallback, useEffect, useState } from "react";
import { api } from "../api/client";
import { integrationAgents } from "../api/integrationAgents";
import { Icon } from "../lib/icons";
import { GoogleOAuthSetup } from "./GoogleOAuthSetup";
import { integrationError } from "../lib/integrationError";
import { useAppStore } from "../store";
import { sessionFileUrl } from "../store/helpers";
import { EmailCommandSettings, type EmailCommandStatus, type GmailRole } from "./EmailCommandSettings";
import { gmailAccessChanged } from "./GmailAccessAction";
import { IntegrationAccountLabel, type SavedAccountLabel } from "./IntegrationAccountLabel";
import { accountDisplayName } from "./useIntegrationAccounts";

type Connection = { id?: string; label?: string | null; send_enabled?: boolean; write_agents?: string[]; connected: boolean; needs_verification?: boolean; configured: boolean; email: string | null; agents: string[]; pending: boolean; authorization_error: string; redirect_uri: string };
type AccountInventory = Connection & { accounts?: Connection[] };
type Agent = { id: string; name: string };
type OutboxMessage = { id: string; status: string; approval_by_email?: boolean; message: {
  from: string; to: string; subject: string; body: string; session_id?: string;
  attachments?: { path: string; filename: string; bytes: number }[];
} };
const emailCommands = (change?: object) => api<EmailCommandStatus>("/api/email-commands", change &&
  { method: "POST", body: JSON.stringify(change) });
const base = "/api/integrations/gmail";
const gmailEndpoint = (account: string) => account === "gmail" ? base : `${base}/accounts/${encodeURIComponent(account)}`;
const button = "inline-flex items-center justify-center gap-2 rounded-lg border border-line px-3 py-2 text-xs font-medium text-ink transition-colors hover:bg-surface focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:cursor-not-allowed disabled:opacity-50";

export function GmailIntegration() {
  const agentId = useAppStore(s => s.activePersonaId);
  const chatId = useAppStore(s => s.sessionId);
  const focus = useAppStore(s => s.searchKeyFocus);
  const clearFocus = useAppStore(s => s.clearSearchKeyFocus);
  const [connection, setConnection] = useState<Connection | null>(null);
  const [accounts, setAccounts] = useState<Connection[]>([]);
  const [account, setAccount] = useState("gmail");
  const endpoint = gmailEndpoint(account);
  const [pairStatus, setPairStatus] = useState<EmailCommandStatus>();
  const [agents, setAgents] = useState<Agent[]>([]);
  const [assigned, setAssigned] = useState<string[]>([]);
  const [writeAssigned, setWriteAssigned] = useState<string[]>([]);
  const [outbox, setOutbox] = useState<OutboxMessage[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const [signInRole, setSignInRole] = useState<GmailRole>();
  const [manageOpen, setManageOpen] = useState(false);
  const [authorizationUrl, setAuthorizationUrl] = useState("");
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [reload, setReload] = useState(0);
  useEffect(() => {
    if (focus !== "gmail-access") return;
    setManageOpen(true);
    const section = document.getElementById("gmail-access-settings");
    section?.querySelector<HTMLButtonElement>('button[aria-expanded="false"]')?.click();
    section?.scrollIntoView?.({block: "nearest"});
    section?.focus();
    clearFocus();
  }, [focus, clearFocus]);
  const select = useCallback((row: Connection) => {
    const assignments = Array.isArray(row.agents) ? row.agents : [];
    setAccount(row.id || "gmail");
    setConnection({ ...row, agents: assignments });
    setAssigned(assignments);
    setWriteAssigned(row.write_agents || []);
  }, []);
  const apply = useCallback((row: Connection) => {
    const id = row.id || account;
    const updated = { ...row, id };
    setAccounts(old => old.some(item => item.id === id) ? old.map(item => item.id === id ? updated : item) : [...old, updated]);
    select(updated);
  }, [account, select]);
  const applyInventory = useCallback((row: AccountInventory) => {
    const { accounts: others = [], ...primary } = row;
    const next = [{ ...primary, id: "gmail" }, ...others];
    const selected = next.find(item => item.pending) ?? next.find(item => item.connected) ?? next[0];
    setAccounts(next);
    select(selected);
    setWaiting(selected.pending);
    if (selected.authorization_error) setError(selected.authorization_error);
  }, [select]);
  function disconnectView(row: Connection) {
    if (account === "gmail") apply(row);
    else {
      const remaining = accounts.filter(item => item.id !== account);
      setAccounts(remaining);
      select(remaining.find(item => item.connected) ?? remaining[0]);
    }
    setWaiting(false); setAuthorizationUrl(""); setOutbox(null);
    window.dispatchEvent(new Event(gmailAccessChanged));
  }
  async function run(action: () => Promise<void>) {
    setBusy(true); setError(""); setMessage("");
    try { await action(); } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }
  useEffect(() => {
    let cancelled = false;
    setError("");
    void integrationAgents().then(data => {
      if (!cancelled) setAgents(Array.isArray(data.agents) ? data.agents : []);
    }).catch(e => { if (!cancelled) setError(integrationError(e)); });
    void api<AccountInventory>(base).then(row => {
      if (!cancelled) applyInventory(row);
    }).catch(e => { if (!cancelled) setError(integrationError(e)); });
    return () => { cancelled = true; };
  }, [reload, applyInventory]);
  useEffect(() => {
    if (!waiting) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    async function poll() {
      try {
        const row = await api<Connection>(endpoint);
        if (cancelled) return;
        if (row.pending) { timer = setTimeout(poll, 2500); return; }
        setWaiting(false); setAuthorizationUrl(""); apply(row);
        if (row.authorization_error) setError(row.authorization_error);
        else if (row.connected && signInRole === "owner") setMessage("Your Gmail is connected.");
        else if (row.connected && signInRole === "mailbox") setMessage(row.send_enabled
          ? "Kageha’s mailbox has sending permission."
          : "Kageha’s mailbox is connected. Allow it to send to finish setup.");
        else if (row.send_enabled) setMessage("Google granted Gmail sending permission. Select agents for send preparation and save access below.");
        else if (row.connected) setMessage("Gmail is connected for reading. Sending requires a separate Google grant.");
        else setError("Google sign-in expired or was cancelled. Please try again.");
        window.dispatchEvent(new Event(gmailAccessChanged));
      } catch (e) { if (!cancelled) { setWaiting(false); setError(String(e)); } }
    }
    timer = setTimeout(poll, 2500);
    return () => { cancelled = true; clearTimeout(timer); };
  }, [endpoint, waiting, apply, signInRole]);

  function connect(mode: "connect" | "send" | "add" = "connect", target = account, role?: GmailRole) {
    // Open synchronously to avoid popup blockers after the API request resolves.
    const popup = window.open("about:blank", "_blank");
    if (popup) popup.opener = null;
    void run(async () => {
      try {
        const data = await api<{ authorization_url: string; account?: string }>(mode === "add" ? base + "/accounts" : gmailEndpoint(target) + "/connect", {
          method: "POST", ...(mode === "send" ? { body: JSON.stringify({ enable_send: true }) } : {}),
        });
        const id = mode === "add" ? data.account : target;
        if (!id || !data.authorization_url || !connection) throw new Error("Kageha could not start Google sign-in. Try again.");
        const prior = accounts.find(item => item.id === id);
        const pending = prior ?? { ...connection, label: null, email: null, connected: false, needs_verification: false,
          send_enabled: false, agents: [], write_agents: [] };
        apply({ ...pending, id, pending: true, authorization_error: "" });
        setOutbox(null);
        setSignInRole(role);
        setAuthorizationUrl(data.authorization_url); setWaiting(true);
        if (popup) popup.location.href = data.authorization_url;
      } catch (e) { popup?.close(); throw e; }
    });
  }

  const connectedCount = accounts.filter(item => item.connected).length;
  const disconnect = <button className={button} disabled={busy || waiting} onClick={() => void run(async () => {
    disconnectView(await api<Connection>(endpoint, { method: "DELETE" }));
    setMessage("Gmail disconnected from Kageha. You can also remove app access in your Google account.");
  })}>Disconnect Gmail</button>;
  const oauthSetup = connection && <details className="rounded-xl border border-line bg-surface p-4" open={!connection.configured || undefined}>
    <summary className="cursor-pointer text-sm font-medium text-ink">Google OAuth setup</summary>
    <GoogleOAuthSetup onSaved={async () => { applyInventory(await api<AccountInventory>(base)); setAuthorizationUrl(""); setOutbox(null); window.dispatchEvent(new Event(gmailAccessChanged)); }} />
  </details>;
  return <div id="gmail-access-settings" tabIndex={-1}><IntegrationPanel name="Gmail" description="Email and briefings" connected={connection ? connectedCount > 0 : undefined} attention={waiting ? "Awaiting sign-in" : pairStatus?.state === "reconnect" ? "Delivery needs attention" : connectedCount ? undefined : connection?.needs_verification ? "Needs verification" : connection ? "Disconnected" : undefined} unavailable={!connection && !!error} icon={<Icon.Mail size={23} />}>
    {error && <p role="alert" className="rounded-xl border border-red-400/20 bg-red-400/5 px-4 py-3 text-sm text-red-400">{error}</p>}
    {error && !connection && <button className={button} onClick={() => setReload(value => value + 1)}>Retry Gmail connection status</button>}
    {message && <p role="status" className="rounded-xl border border-line bg-accent-soft px-4 py-3 text-sm text-ink">{message}</p>}
    {connection && !connection.configured && <div className="rounded-xl border border-line bg-surface p-4 space-y-2">
      <p className="text-sm font-medium text-ink">Google sign-in needs setup</p>
      <p className="text-xs leading-relaxed text-muted">The server administrator needs to configure Google OAuth before you can connect.</p>
      <details className="text-xs text-muted"><summary className="cursor-pointer">Setup instructions</summary>
        <ol className="mt-3 list-decimal space-y-2 pl-4">
          <li>Enable Gmail API in <a className="underline" href="https://console.cloud.google.com/apis/library/gmail.googleapis.com" target="_blank" rel="noreferrer">Google Cloud</a> and configure the Google Auth consent screen.</li>
          <li>Create a Web application OAuth client. Add your Kageha URL followed by <code className="break-all">/api/integrations/gmail/callback</code> as an authorized redirect URI.</li>
          <li>Enter your Client ID, Client Secret, and redirect URI in Google OAuth setup below.</li>
          <li>For testing, add your Google account to the app’s test users.</li>
        </ol>
      </details>
    </div>}
    {!connection?.configured && oauthSetup}
    {connection?.configured && <EmailCommandSettings key={reload} request={emailCommands} onStatus={setPairStatus}
      signIn={{ accounts, disabled: busy || waiting, connect: (role, id, allowSending) => connect(allowSending ? "send" : id ? "connect" : "add", id, role) }} />}
    {waiting && <div role="status" className="rounded-xl border border-line bg-surface p-4 space-y-3">
      <p className="text-sm font-medium text-ink">Finish connecting on Google</p>
      <p className="text-xs text-muted">{signInRole === "owner" ? "Choose the personal Gmail account that receives your briefings." :
        signInRole === "mailbox" ? "Choose the separate Gmail account Kageha uses to send email." : "Choose your account and approve Gmail access."} This panel updates automatically.</p>
      {authorizationUrl && <a href={authorizationUrl} target="_blank" rel="noreferrer" className={button}>Open Google sign-in <Icon.External size={14} /></a>}
      <button disabled={busy} className={button} onClick={() => void run(async () => {
        const row = await api<Connection>(endpoint + "/cancel", { method: "POST" });
        if (account !== "gmail" && !row.email) disconnectView(row);
        else { apply(row); setWaiting(false); setAuthorizationUrl(""); }
      })}>Cancel sign-in</button>
    </div>}
    {connection?.configured && <details id="gmail-account-access" open={manageOpen} onToggle={event => setManageOpen(event.currentTarget.open)} className="rounded-xl border border-line bg-surface p-4">
      <summary className="cursor-pointer text-sm font-medium text-ink">Manage Gmail accounts and agent access</summary>
      <div className="mt-4 space-y-4">
    {connection?.configured && (accounts.length > 1 || connection.connected) && <div className="flex flex-wrap items-end gap-2">
      {accounts.length > 1 && <label className="min-w-0 flex-1 space-y-1 text-sm">
        <span>Gmail account</span>
        <select className="block w-full truncate rounded-lg border border-line bg-canvas px-3 py-2 text-sm" value={account} disabled={busy || waiting} onChange={event => {
          const next = accounts.find(item => item.id === event.target.value);
          if (!next) return;
          select(next); setOutbox(null); setMessage(""); setError(next.authorization_error || ""); setWaiting(next.pending);
        }}>
          {accounts.map(item => <option key={item.id} value={item.id}>{accountDisplayName(item.label, item.email || (item.id === "gmail" ? "Primary account" : "New Gmail account"))}{item.id === "gmail" && item.email ? " (primary)" : ""}</option>)}
        </select>
      </label>}
      <button type="button" className={button} disabled={busy || waiting} onClick={() => connect("add")}>Add Gmail account</button>
    </div>}
    {connection?.connected && <p className="text-sm text-ink">Connected as <strong className="break-all">{connection.email}</strong> · {connection.agents.length} agents assigned</p>}
    {connection?.configured && !waiting && <button className={button + " ka-github-primary min-h-10 w-full"} disabled={busy} onClick={() => connect()}>{connection.connected ? "Reconnect with Google" : "Connect with Google"}</button>}
    {connection?.connected && !connection.send_enabled && !waiting && (
      <button className={button} disabled={busy} onClick={() => connect("send")}>Add Gmail sending permission</button>
    )}
    {connection?.connected && <>
      <IntegrationAccountLabel key={account} value={connection.label} disabled={busy || waiting}
        onSave={label => run(async () => {
          const saved = await api<SavedAccountLabel>(endpoint + "/label", { method: "PUT", body: JSON.stringify({ label }) });
          setConnection(row => row && { ...row, label: saved.label });
          setAccounts(rows => rows.map(row => row.id === account ? { ...row, label: saved.label } : row));
          setMessage("Account label saved.");
        })} />
      <div className="flex flex-wrap gap-2">
        <button className={button} disabled={busy || waiting} onClick={() => void run(async () => { apply(await api<Connection>(endpoint + "/check", { method: "POST" })); setMessage("Gmail connection is working."); })}>Check Gmail connection</button>
        {disconnect}
      </div>
      <fieldset disabled={busy || waiting} className="space-y-3 border-t border-line pt-4">
        <legend className="text-sm font-medium text-ink">Agent access</legend>
        <p className="text-xs text-muted">Selected agents can search and read the connected mailbox.</p>
        {chatId && <p className="text-xs text-muted">Current chat agent: {agents.find(agent => agent.id === agentId)?.name || agentId} · {connection.agents.includes(agentId) ? "Can read Gmail" : "Gmail access needed"}</p>}
        {agents.map(agent => <label key={agent.id} className="flex items-center gap-2 text-sm text-ink"><input type="checkbox" checked={assigned.includes(agent.id)} disabled={agent.id === "main"} onChange={() => setAssigned(old => old.includes(agent.id) ? old.filter(id => id !== agent.id) : [...old, agent.id])} />{agent.name}</label>)}
        {connection.send_enabled && <fieldset className="space-y-2">
          <legend className="text-xs font-medium text-ink">Agents that can prepare outgoing mail</legend>
          {agents.filter(agent => assigned.includes(agent.id)).map(agent => (
            <label key={agent.id} className="flex items-center gap-2 text-sm text-ink">
              <input type="checkbox" checked={writeAssigned.includes(agent.id)} onChange={() => setWriteAssigned(old =>
                old.includes(agent.id) ? old.filter(id => id !== agent.id) : [...old, agent.id])} />
              {agent.name}
            </label>
          ))}
        </fieldset>}
        <button className={button} onClick={() => void run(async () => {
          await api<Connection>(endpoint + "/access", { method: "PUT", body: JSON.stringify({
            agents: assigned, expected_agents: connection.agents,
            ...(connection.send_enabled ? { write_agents: writeAssigned.filter(id => assigned.includes(id)) } : {}),
          }) });
          const saved = await api<Connection>(endpoint);
          apply(saved);
          if (!saved.connected || saved.agents.length !== assigned.length || assigned.some(id => !saved.agents.includes(id)))
            throw new Error("Gmail access could not be verified. Review the current assignments.");
          window.dispatchEvent(new Event(gmailAccessChanged));
          setMessage("Gmail access saved and verified.");
        })}>Save Gmail access</button>
      </fieldset>
      <div className="space-y-2 border-t border-line pt-4">
        <button className={button} disabled={busy} onClick={() => void run(async () => {
          setOutbox((await api<{ messages: OutboxMessage[] }>(endpoint + "/outbox")).messages);
        })}>Review queued email</button>
        {outbox?.length === 0 && <p className="text-xs text-muted">No queued email.</p>}
        {outbox?.map(item => <article key={item.id} className="space-y-2 rounded-xl border border-line p-3 text-sm">
          <p className="font-medium text-ink">{item.message.subject}</p>
          <p className="break-all text-xs text-muted">From {item.message.from} · To {item.message.to}</p>
          <p className="max-h-60 overflow-auto whitespace-pre-wrap break-words text-ink">{item.message.body}</p>
          {item.message.session_id && item.message.attachments?.map(file =>
            <a className="block break-all text-xs text-accent underline" key={file.path}
              href={sessionFileUrl(item.message.session_id!, file.path)} download={file.filename}>
              {file.filename} ({Math.ceil(file.bytes / 1024)} KB)
            </a>)}
          {item.status === "pending_review" && item.approval_by_email
            ? <p className="text-xs text-muted" role="status">Waiting for your approval reply in Gmail.</p>
            : item.status === "pending_review" ? <button className={button} disabled={busy || !connection.send_enabled}
            onClick={() => void run(async () => {
              const result = await api<{ status: string }>(endpoint + "/outbox/" + encodeURIComponent(item.id), { method: "POST" });
              setOutbox(old => old?.map(row => row.id === item.id ? { ...row, status: result.status } : row) ?? null);
            })}>Send this email</button> : <p className="text-xs text-muted" role="status">{item.status === "sent"
              ? "Sent" : "Delivery unverified. Check Gmail Sent before creating another email."}</p>}
        </article>)}
      </div>
    </>}
    {!connection?.connected && (connection?.email || (account !== "gmail" && !waiting)) && disconnect}
    {oauthSetup}
      </div>
    </details>}
  </IntegrationPanel></div>;
}

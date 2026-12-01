import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../api/client";
import { integrationAgents } from "../api/integrationAgents";
import { IntegrationPanel } from "./IntegrationPanel";
import { GoogleOAuthSetup } from "./GoogleOAuthSetup";
import { IntegrationAccountPicker } from "./IntegrationAccountPicker";
import { IntegrationAccountLabel, type SavedAccountLabel } from "./IntegrationAccountLabel";
import { accountDisplayName, useIntegrationAccounts, type AccountInventory } from "./useIntegrationAccounts";
import { useAppStore } from "../store";

type Connection = { connected: boolean; label?: string | null; configured: boolean; content_access?: boolean; setup_source?: string; pending: boolean; needs_verification?: boolean; authorization_error?: string; email?: string; agents: string[] };
type Agent = { id: string; name: string };
const button = "inline-flex items-center justify-center gap-2 rounded-lg border border-line px-3 py-2 text-xs font-medium text-ink disabled:opacity-50";

export function GoogleCalendarIntegration() { return <GoogleReadIntegration integration="google-calendar" />; }
export function GoogleDriveIntegration() { return <GoogleReadIntegration integration="google-drive" />; }

/** Native read-only Google authorization and agent assignments. */
function GoogleReadIntegration({ integration }: { integration: "google-calendar" | "google-drive" }) {
  const drive = integration === "google-drive";
  const service = drive ? "Google Drive" : "Google Calendar";
  const { base, accounts, account, setAccount, connection, endpoint, load, apply, remove, setLabel } = useIntegrationAccounts<Connection>(integration);
  const [agents, setAgents] = useState<Agent[]>([]);
  const [assigned, setAssigned] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const [authorizationUrl, setAuthorizationUrl] = useState("");
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [opened, setOpened] = useState(false);
  const focus = useAppStore(s => s.searchKeyFocus);
  const clearFocus = useAppStore(s => s.clearSearchKeyFocus);
  const section = useRef<HTMLDivElement>(null);
  const preferredAccount = useRef("");
  const loadInventory = useCallback((row: AccountInventory<Connection>) => {
    const fallback = load(row);
    const target = preferredAccount.current;
    const selected = target === integration ? row : row.accounts?.find(item => item.id === target) ?? fallback;
    if (selected !== fallback) setAccount(target);
    preferredAccount.current = "";
    setWaiting(selected.pending);
    setAuthorizationUrl("");
    if (selected.authorization_error) setError(selected.authorization_error);
  }, [integration, load, setAccount]);
  useEffect(() => {
    if (!drive || !focus?.startsWith("drive-access:")) return;
    const target = focus.slice("drive-access:".length);
    if (accounts.some(item => item.id === target)) {
      const selected = accounts.find(item => item.id === target)!;
      setAccount(target); setWaiting(selected.pending); setAuthorizationUrl("");
      setMessage(""); setError(selected.authorization_error || "");
    } else preferredAccount.current = target;
    section.current?.querySelector<HTMLButtonElement>('button[aria-expanded="false"]')?.click();
    section.current?.scrollIntoView?.({block: "nearest"});
    section.current?.focus();
    clearFocus();
  }, [accounts, clearFocus, drive, focus, setAccount]);
  useEffect(() => { setAssigned(connection?.agents ?? []); }, [account, connection?.agents]);
  async function run(action: () => Promise<void>) {
    setBusy(true); setError(""); setMessage("");
    try { await action(); } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setBusy(false); }
  }
  useEffect(() => {
    if (!opened) return;
    let cancelled = false;
    void api<AccountInventory<Connection>>(base).then(row => { if (!cancelled) loadInventory(row); })
      .catch(e => { if (!cancelled) setError(String(e)); });
    void integrationAgents().then(data => { if (!cancelled) setAgents(data.agents); })
      .catch(e => { if (!cancelled) setError(String(e)); });
    return () => { cancelled = true; };
  }, [opened, base, loadInventory]);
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
        else if (row.connected) setMessage(`${service} connected.`);
        else setError("Google sign-in expired or was cancelled. Please try again.");
      } catch (e) { if (!cancelled) { setWaiting(false); setError(String(e)); } }
    }
    timer = setTimeout(poll, 2500);
    return () => { cancelled = true; clearTimeout(timer); };
  }, [waiting, endpoint, service, apply]);
  function connect(add = false, allowContent = false) {
    const popup = window.open("about:blank", "_blank");
    if (popup) popup.opener = null;
    void run(async () => {
      try {
        const result = await api<{ authorization_url: string; account?: string }>(add ? base + "/accounts" : endpoint + "/connect", {
          method: "POST", ...(allowContent ? {body: JSON.stringify({enable_drive_content: true})} : {}),
        });
        if (result.account && connection) {
          apply({ ...connection, label: null, connected: false, pending: true, needs_verification: false,
            authorization_error: undefined, email: undefined, agents: [] }, result.account);
        }
        setAuthorizationUrl(result.authorization_url); setWaiting(true);
        if (popup) popup.location.href = result.authorization_url;
      } catch (e) { popup?.close(); throw e; }
    });
  }
  const disconnect = <button className={button} disabled={busy || waiting} onClick={() => void run(async () => {
    remove(await api<Connection>(endpoint, { method: "DELETE" }));
    setMessage(`${service} account disconnected.`);
  })}>Disconnect</button>;
  return <div ref={section} tabIndex={drive ? -1 : undefined}><IntegrationPanel name={service} description={drive ? "Read files and metadata" : "Read calendars and events"}
    connected={connection ? accounts.some(row => row.connected) : undefined} onOpen={() => setOpened(true)}
    icon={drive ? <svg aria-hidden="true" width="23" height="23" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><path d="M8 3h7l7 12-3 5H5l-3-5zM8 3l7 12M2 15h13M15 15l-3 5"/></svg> : <svg aria-hidden="true" width="23" height="23" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7"><rect x="3" y="5" width="18" height="16" rx="2"/><path d="M7 2v6M17 2v6M3 10h18"/></svg>}
    attention={waiting ? "Awaiting sign-in" : connection?.needs_verification ? "Needs verification" : undefined} unavailable={!connection && !!error}>
    <p className="text-xs text-muted">{drive ? "Read file lists and metadata. File contents require a separate read-only Google permission." : "Read calendar lists and primary-calendar events. This connection does not create or change events."}</p>
    {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
    {message && <p role="status" className="text-sm">{message}</p>}
    {connection?.setup_source === "shared_google_client" && <p className="text-xs text-muted">Uses the existing Google OAuth client. Each account requires its own sign-in and permission.</p>}
    {connection && <details className="rounded-xl border border-line bg-surface p-4" open={!connection.configured || undefined}>
      <summary className="cursor-pointer text-sm font-medium">Google OAuth setup</summary>
      <GoogleOAuthSetup integration={integration} onSaved={async () => loadInventory(await api<AccountInventory<Connection>>(base))} />
    </details>}
    {connection?.configured && (connection.connected || accounts.length > 1) && <div className="flex flex-wrap items-end gap-2">
      {accounts.length > 1 && <IntegrationAccountPicker service={service} value={account}
        accounts={accounts.map(item => ({ id: item.id, label: accountDisplayName(item.label, item.email
          ? `${item.email}${item.id === integration ? " (primary)" : ""}`
          : item.id === integration ? "Primary account" : "New account") }))}
        disabled={busy || waiting} onChange={next => {
          const selected = accounts.find(item => item.id === next);
          if (!selected) return;
          setAccount(next); setWaiting(selected.pending); setAuthorizationUrl("");
          setMessage(""); setError(selected.authorization_error || "");
        }} />}
      <button type="button" className={button} disabled={busy || waiting} onClick={() => connect(true)}>Add {service} account</button>
    </div>}
    {connection?.connected && <p className="text-sm">Connected{connection.email ? ` as ${connection.email}` : ""}.</p>}
    {connection?.configured && !waiting && <button className={button} disabled={busy} onClick={() => connect(false, drive && connection.content_access === true)}>{connection.connected ? `Reconnect ${service}` : `Connect ${service}`}</button>}
    {drive && connection?.configured && connection.connected && <div className="space-y-2">
      <p className="text-xs text-muted">{connection.content_access ? "File content access enabled." : "Metadata access only."} With content access, assigned agents can read files this Google account can download.</p>
      <button className={button} disabled={busy || waiting} onClick={() => connect(false, connection.content_access !== true)}>
        {connection.content_access ? "Switch to metadata only" : "Allow read-only file contents"}
      </button>
    </div>}
    {waiting && <div role="status" className="space-y-2"><p>Finish connecting on Google.</p>
      {authorizationUrl && <a href={authorizationUrl} target="_blank" rel="noreferrer" className={button}>Open Google sign-in</a>}
      <button className={button} disabled={busy} onClick={() => void run(async () => {
        const row = await api<Connection>(endpoint + "/cancel", { method: "POST" });
        if (account !== integration && !row.connected && !row.email) remove(row);
        else apply(row);
        setWaiting(false); setAuthorizationUrl("");
      })}>Cancel sign-in</button>
    </div>}
    {connection?.connected && <>
      <IntegrationAccountLabel key={account} value={connection.label} disabled={busy || waiting}
        onSave={label => run(async () => {
          const saved = await api<SavedAccountLabel>(endpoint + "/label", { method: "PUT", body: JSON.stringify({ label }) });
          setLabel(saved.label); setMessage("Account label saved.");
        })} />
      <button className={button} disabled={busy || waiting} onClick={() => void run(async () => { apply(await api<Connection>(endpoint + "/check", { method: "POST" })); setMessage(`${service} connection is working.`); })}>Check connection</button>
      {disconnect}
      <fieldset disabled={busy || waiting} className="space-y-2 border-t border-line pt-4"><legend className="text-sm font-medium">Agent access</legend>
        {agents.map(agent => <label key={agent.id} className="flex items-center gap-2 text-sm"><input type="checkbox" checked={assigned.includes(agent.id)} disabled={agent.id === "main"} onChange={() => setAssigned(old => old.includes(agent.id) ? old.filter(id => id !== agent.id) : [...old, agent.id])} />{agent.name}</label>)}
        <button className={button} onClick={() => void run(async () => { const row = await api<Connection>(endpoint + "/access", { method: "PUT", body: JSON.stringify({ agents: assigned, expected_agents: connection.agents }) }); apply(row); setMessage(`${service} access saved.`); })}>Save {drive ? "Drive" : "calendar"} access</button>
      </fieldset>
    </>}
    {!connection?.connected && !waiting && (connection?.needs_verification || account !== integration) && disconnect}
  </IntegrationPanel></div>;
}

import { useEffect, useState, type FormEvent } from "react";
import { api } from "../api/client";
import { Icon } from "../lib/icons";
import { IntegrationPanel } from "./IntegrationPanel";
import { TwitterSettings } from "./TwitterIntegration";
import { IntegrationAccountLabel, type SavedAccountLabel } from "./IntegrationAccountLabel";
import { accountDisplayName } from "./useIntegrationAccounts";

const base = "/api/extensions/settings";
const action = "rounded-lg border border-line px-3 py-2 text-sm font-medium disabled:opacity-50";
const input = "block w-full rounded-lg border border-line bg-canvas px-3 py-2 text-sm";

export type SettingsExtension = { id: string; title: string; kind: "standalone" | "plugin"; enabled: boolean };
type Field = { key: string; title: string; description?: string; type: "text" | "password" | "boolean" | "select"; required: boolean; options: string[] };
type ZohoAccount = { id: string; label?: string | null; custom_label?: string | null; enabled: boolean };
type State = {
  id?: string; title: string; enabled: boolean; revision: number; fields: Field[];
  values?: Record<string, string | boolean | null>; saved?: string[];
  status: "needs_setup" | "configured" | "locked"; error?: string; mailbox?: Mailbox;
  accounts?: ZohoAccount[]; account_label?: string | null; label?: string | null;
};
type Mailbox = { connected: boolean; configured?: boolean; error?: string; mailboxes?: { id: string; label: string }[] };
const regions = [
  ["us", "United States"], ["eu", "European Union"], ["in", "India"], ["au", "Australia"],
  ["jp", "Japan"], ["ca", "Canada"], ["cn", "China"], ["ae", "United Arab Emirates"], ["sa", "Saudi Arabia"],
];
const scopes = "ZohoMail.accounts.READ,ZohoMail.folders.READ,ZohoMail.messages.READ";

export function InstalledExtensionConnections({ onConfigure }: { onConfigure: (id: string) => void }) {
  const [items, setItems] = useState<SettingsExtension[]>([]);
  const [error, setError] = useState("");
  useEffect(() => {
    const cancel = new AbortController();
    void api<{ extensions: SettingsExtension[] }>(base, { signal: cancel.signal })
      .then(result => setItems((result.extensions ?? []).filter(item => item.kind === "standalone")))
      .catch(error => { if (!cancel.signal.aborted) setError(String(error)); });
    return () => cancel.abort();
  }, []);
  if (!items.length && !error) return null;
  return <section className="border-b border-line px-4 py-3" aria-label="Installed connections">
    {error && <p role="alert" className="text-sm text-muted">{error}</p>}
    {items.map(item => <div key={item.id} className="flex items-center justify-between gap-3 py-1">
      <div><h3 className="text-sm font-semibold">{item.title}</h3>
        <p className="text-xs text-muted">{item.id === "zoho-mail" ? (item.enabled ? "Mail connector enabled" : "Mail connector disabled")
          : (item.enabled ? "Configured" : "Needs setup")}</p></div>
      <button type="button" className={action} aria-label={`Configure ${item.title}`} onClick={() => onConfigure(item.id)}>Configure</button>
    </div>)}
  </section>;
}

export function ZohoMailIntegration() {
  const [opened, setOpened] = useState(false);
  const [status, setStatus] = useState("Configure");
  return <IntegrationPanel name="Zoho Mail" description="Read and search your Zoho mailboxes"
    connected={status === "Connected"} attention={status === "Connected" ? undefined : status}
    onOpen={() => setOpened(true)} icon={<Icon.Mail size={23} />}>
    {opened && <ExtensionSettings id="zoho-mail" onStatus={setStatus} />}
  </IntegrationPanel>;
}

type SettingsProps = { id: string; onBack?: () => void; onStatus?: (status: string) => void };

export function ExtensionSettings(props: SettingsProps) {
  if (props.id === "twitter") return <TwitterSettings onBack={props.onBack} onStatus={props.onStatus} />;
  return <McpExtensionSettings key={props.id} {...props} />;
}

function McpExtensionSettings({ id, onBack, onStatus }: SettingsProps) {
  const zoho = id === "zoho-mail";
  const [account, setAccount] = useState(id);
  const [accounts, setAccounts] = useState<ZohoAccount[]>([]);
  const [primaryLabel, setPrimaryLabel] = useState("");
  const [primaryCustomLabel, setPrimaryCustomLabel] = useState<string | null>(null);
  const creating = zoho && account === "new";
  const url = creating ? `${base}/${id}/accounts` : `${base}/${encodeURIComponent(account)}`;
  const [state, setState] = useState<State>();
  const [changes, setChanges] = useState<Record<string, string | boolean>>({});
  const [enabled, setEnabled] = useState(false);
  const [mode, setMode] = useState<"code" | "refresh_token">("code");
  const [mailbox, setMailbox] = useState<Mailbox>();
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [reload, setReload] = useState(0);
  const secure = typeof window !== "undefined" && (window.location.protocol === "https:"
    || ["localhost", "127.0.0.1", "[::1]"].includes(window.location.hostname));

  useEffect(() => {
    if (creating) {
      setState({ title: "Zoho Mail", enabled: true, revision: 0, fields: [], values: { region: "us" }, status: "needs_setup" });
      setEnabled(true);
      return;
    }
    const cancel = new AbortController();
    async function load() {
      setBusy("load");
      setError("");
      try {
        const saved = await api<State>(url, { signal: cancel.signal });
        if (cancel.signal.aborted) return;
        setState(saved);
        setEnabled(saved.enabled);
        if (zoho && account === id) {
          setAccounts(saved.accounts || []);
          setPrimaryLabel(saved.account_label || "");
          setPrimaryCustomLabel(saved.label ?? null);
        }
        if (zoho && saved.status !== "locked") {
          const checked = await api<Mailbox>(url + "/test", { method: "POST", signal: cancel.signal });
          if (!cancel.signal.aborted) {
            setMailbox(checked);
            if (account === id && !saved.account_label && checked.mailboxes?.length === 1) setPrimaryLabel(checked.mailboxes[0].label);
          }
        }
      } catch (error) {
        if (!cancel.signal.aborted) setError(error instanceof Error ? error.message : String(error));
      } finally {
        if (!cancel.signal.aborted) setBusy("");
      }
    }
    void load();
    return () => cancel.abort();
  }, [url, zoho, reload, creating, account, id]);

  function selectAccount(next: string) {
    setState(undefined); setMailbox(undefined); setChanges({}); setMode("code");
    setError(""); setMessage(""); setAccount(next);
  }

  const value = (key: string) => changes[key] ?? state?.values?.[key] ?? "";
  const change = (key: string, next: string | boolean) => setChanges(old => ({ ...old, [key]: next }));
  const hasSecret = (key: string) => state?.saved?.includes(key) ?? false;
  const chooseMode = (next: "code" | "refresh_token") => {
    setMode(next);
    setChanges(old => { const copy = { ...old }; delete copy.code; delete copy.refresh_token; return copy; });
  };

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!state || !secure || busy) return;
    const posted = { ...changes };
    if (zoho) {
      for (const key of ["client_id", "client_secret", "code", "refresh_token"]) {
        const field = posted[key];
        if (typeof field === "string" && !field.trim()) delete posted[key];
      }
      delete posted[mode === "code" ? "refresh_token" : "code"];
      if (Object.keys(posted).length && !("region" in posted)) posted.region = value("region");
      if (enabled && state.status === "needs_setup" && !mailbox?.connected
          && !(posted.client_id && posted.client_secret && posted[mode])) {
        setError("Enter the Client ID, Client Secret, and your chosen code or token to connect Zoho Mail.");
        return;
      }
    }
    setBusy("save"); setError(""); setMessage("");
    try {
      const saved = await api<State>(url, {
        method: creating ? "POST" : "PUT", body: JSON.stringify({ revision: state.revision, enabled, values: posted }),
      });
      setState(saved); setEnabled(saved.enabled); setChanges({});
      if (saved.mailbox) setMailbox(saved.mailbox);
      if (zoho && saved.id && saved.id !== id) {
        const summary = { id: saved.id, label: saved.account_label, custom_label: saved.label, enabled: saved.enabled };
        setAccounts(old => [...old.filter(item => item.id !== summary.id), summary]);
        setAccount(summary.id);
      }
      if (zoho && account === id) {
        if (saved.account_label) setPrimaryLabel(saved.account_label);
        setPrimaryCustomLabel(saved.label ?? null);
      }
      setMessage(creating ? "Zoho Mail account connected." : "Settings saved.");
    } catch (error) {
      setError(error instanceof Error ? error.message : String(error));
    } finally { setBusy(""); }
  }

  async function saveAccountLabel(label: string) {
    setBusy("label"); setError(""); setMessage("");
    try {
      const saved = await api<SavedAccountLabel>(url + "/label", { method: "PUT", body: JSON.stringify({ label }) });
      setState(current => current && { ...current, ...saved });
      if (account === id) setPrimaryCustomLabel(saved.label);
      else setAccounts(items => items.map(item => item.id === account ? { ...item, custom_label: saved.label } : item));
      setMessage("Account label saved.");
    } catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(""); }
  }

  async function removeAccount() {
    setBusy("remove"); setError(""); setMessage("");
    try {
      await api(url, { method: "DELETE" });
      setAccounts(old => old.filter(item => item.id !== account));
      selectAccount(id);
      setMessage("Zoho Mail account disconnected.");
    } catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(""); }
  }

  async function test() {
    setBusy("test"); setError(""); setMessage("");
    try {
      if (zoho) {
        setMailbox(await api<Mailbox>(url + "/test", { method: "POST" }));
      } else {
        const result = await api<{ servers: { ok: boolean; tools: number }[] }>(url + "/test", { method: "POST" });
        if (result.servers?.[0]?.ok) setMessage(`Connection works · ${result.servers[0].tools} tools`);
      }
    } catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(""); }
  }

  const password = (key: string, label: string) => <label className="block space-y-1 text-sm">
    <span>{label}</span>
    <input className={input} type="password" autoComplete="new-password" value={String(changes[key] ?? "")}
      placeholder={hasSecret(key) ? "Saved · enter a replacement" : undefined} onChange={e => change(key, e.target.value)} />
  </label>;

  const status = state?.status === "locked" ? "Credentials locked" : zoho
    ? mailbox?.connected ? (state?.enabled ? "Connected" : "Disabled") : mailbox?.error ? "Verification failed"
      : busy === "load" ? "Checking mailbox…" : state?.status === "configured" ? "Mailbox unverified" : "Needs setup"
    : state?.status === "configured" ? "Settings configured" : "Needs setup";

  useEffect(() => { onStatus?.(state ? status : error ? "Unavailable" : "Checking connection…"); },
    [error, onStatus, state, status]);

  return <section className={onBack ? "mx-auto max-w-xl space-y-4 p-4" : "space-y-4"} aria-label="Extension settings">
    {onBack && <>
      <button type="button" className={action} onClick={onBack}>Back to Extensions</button>
      <header><h3 className="text-lg font-semibold">{state?.title ?? (zoho ? "Zoho Mail" : "Extension settings")}</h3>
        {state && <p role="status" className="text-sm text-muted">{status}</p>}
      </header>
    </>}
    {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
    {mailbox?.error && <p role="alert" className="text-sm text-red-400">{mailbox.error}</p>}
    {message && <p role="status" className="text-sm">{message}</p>}
    {zoho && (state || accounts.length > 0) && <div className="flex flex-wrap items-end gap-2">
      {(accounts.length > 0 || creating) && <label className="min-w-0 flex-1 space-y-1 text-sm">
        <span>Zoho Mail account</span>
        <select className={input + " truncate"} value={account} disabled={!!busy} onChange={e => selectAccount(e.target.value)}>
          <option value={id}>{accountDisplayName(primaryCustomLabel, primaryLabel ? `${primaryLabel} (primary)` : "Primary account")}</option>
          {accounts.map(item => <option key={item.id} value={item.id}>{accountDisplayName(item.custom_label, item.label || "Zoho Mail account")}{item.enabled ? "" : " (disabled)"}</option>)}
          {creating && <option value="new">New Zoho Mail account</option>}
        </select>
      </label>}
      {creating
        ? <button type="button" className={action} disabled={!!busy} onClick={() => selectAccount(id)}>Cancel</button>
        : <button type="button" className={action} disabled={!!busy || !secure || state?.status === "locked"} onClick={() => selectAccount("new")}>Add Zoho account</button>}
    </div>}
    {zoho && !creating && state && state.status !== "locked" && (state.status === "configured" || mailbox?.connected)
      && <IntegrationAccountLabel key={account} value={state.label} disabled={!!busy || !secure} onSave={saveAccountLabel} />}
    {state?.status === "locked" && <div className="space-y-2 text-sm">
      <p>{state.error || "Unlock saved credentials in Settings → Models."}</p>
      <button type="button" className={action} onClick={() => setReload(n => n + 1)}>Check again</button>
    </div>}
    {!state && !busy && <button type="button" className={action} onClick={() => setReload(n => n + 1)}>Retry loading settings</button>}
    {state && <form className="space-y-4" onSubmit={save}>
      {!secure && <p className="text-sm">Open Kageha on the remote Mac at localhost to save settings.</p>}
      <fieldset className="space-y-4" disabled={!!busy || !secure || state.status === "locked"}>
        {!creating && <label className="flex gap-2 text-sm"><input type="checkbox" checked={enabled} onChange={e => setEnabled(e.target.checked)} />Enable {state.title}</label>}
        {zoho ? <>
          <label className="block space-y-1 text-sm"><span>Zoho data center</span>
            <select className={input} value={String(value("region"))} onChange={e => change("region", e.target.value)} required>
              <option value="">Choose a data center</option>
              {regions.map(([key, name]) => <option key={key} value={key}>{name}</option>)}
            </select>
          </label>
          <div className="space-y-1 rounded-lg border border-line p-3 text-sm">
            <p>Create a Self Client in your Zoho API Console. In Generate Code, request these read permissions.</p>
            <code className="block break-all text-xs">{scopes}</code>
            <a className="text-accent underline" href="https://www.zoho.com/developer/oauth/self-client/authorization-code-flow.html" target="_blank" rel="noreferrer">Open Zoho Self Client instructions</a>
          </div>
          {password("client_id", "Zoho Client ID")}
          {password("client_secret", "Zoho Client Secret")}
          <label className="block space-y-1 text-sm"><span>Authorization method</span>
            <select className={input} value={mode} onChange={e => chooseMode(e.target.value as typeof mode)}>
              <option value="code">Use a new authorization code</option>
              <option value="refresh_token">Use an existing refresh token</option>
            </select>
          </label>
          {password(mode, mode === "code" ? "Zoho Authorization Code" : "Zoho Refresh Token")}
          {!creating && <label className="block space-y-1 text-sm"><span>Default mailbox</span>
            <select className={input} value={String(value("mailbox"))} onChange={e => change("mailbox", e.target.value)}>
              <option value="">Automatic</option>
              {String(value("mailbox")) && !mailbox?.mailboxes?.some(item => item.id === value("mailbox")) &&
                <option value={String(value("mailbox"))}>Previously selected mailbox</option>}
              {mailbox?.mailboxes?.map(item => <option key={item.id} value={item.id}>{item.label}</option>)}
            </select>
          </label>}
        </> : state.fields.map(field => field.type === "password"
          ? <div key={field.key}>{password(field.key, field.title)}{field.description && <p className="text-xs text-muted">{field.description}</p>}</div>
          : <label key={field.key} className="block space-y-1 text-sm">
            {field.type === "boolean" ? <span className="flex gap-2"><input type="checkbox" checked={value(field.key) === true} onChange={e => change(field.key, e.target.checked)} />{field.title}</span>
              : <><span>{field.title}</span>{field.type === "select"
                ? <select className={input} value={String(value(field.key))} onChange={e => change(field.key,e.target.value)}>
                  <option value="">Select an option</option>{field.options.map(option => <option key={option}>{option}</option>)}
                  </select>
                : <input className={input} value={String(value(field.key))} onChange={e => change(field.key,e.target.value)} />}</>}
            {field.description && <span className="block text-xs text-muted">{field.description}</span>}
          </label>)}
        <div className="flex flex-wrap gap-2">
          <button type="submit" className={action + " bg-accent-soft text-accent"}>{busy === "save" ? "Saving…" : zoho ? "Save and verify Zoho mailbox" : "Save settings"}</button>
          {!creating && <button type="button" className={action} onClick={() => void test()}>{busy === "test" ? "Testing…" : zoho ? "Test mailbox" : "Test connection"}</button>}
          {zoho && !creating && account !== id && <button type="button" className={action} onClick={() => void removeAccount()}>Disconnect Zoho account</button>}
        </div>
      </fieldset>
    </form>}
  </section>;
}

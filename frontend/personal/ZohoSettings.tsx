import { useState } from "react";

type Mailbox = { connected: boolean; error?: string; mailboxes?: { id: string; label: string }[] };
type Settings = {
  revision: number;
  enabled: boolean;
  status: string;
  values?: { region?: string; mailbox?: string };
  saved?: string[];
  mailbox?: Mailbox;
};
type Ask = <T>(value: object) => Promise<T>;
const connection = "zoho-mail";
const regions = [
  ["us","United States"], ["eu","European Union"], ["in","India"], ["au","Australia"],
  ["jp","Japan"], ["ca","Canada"], ["cn","China"], ["ae","United Arab Emirates"], ["sa","Saudi Arabia"],
];

export function ZohoSettings({ ask, unavailable, open }: { ask: Ask; unavailable?: boolean; open: boolean }) {
  const [settings, setSettings] = useState<Settings>();
  const [values, setValues] = useState<Record<string,string>>({});
  const [mode, setMode] = useState("code");
  const [mailbox, setMailbox] = useState<Mailbox>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError("");
    try { await action(); }
    catch (err) { setError(err instanceof Error ? err.message : "Couldn’t reach Zoho Mail."); }
    finally { setBusy(false); }
  }
  const apply = (state: Settings) => {
    setSettings(state);
    setValues({ region: state.values?.region || "us", mailbox: state.values?.mailbox || "" });
    setMailbox(state.mailbox);
  };
  const load = async () => apply(await ask<Settings>({op:"connection_settings",connection}));
  const save = async (enabled: boolean) => {
    if (!settings) return;
    const posted = { ...values };
    delete posted[mode === "code" ? "refresh_token" : "code"];
    for (const key of ["client_id","client_secret",mode]) if (!posted[key]?.trim()) delete posted[key];
    apply(await ask<Settings>({op:"save_connection",connection,revision:settings.revision,enabled,
      values:enabled ? posted : {}}));
  };
  const set = (key: string, value: string) => setValues(previous => ({...previous,[key]:value}));
  const secret = (key: string, label: string) => <label>{label}
    <input type="password" autoComplete="new-password" value={values[key] || ""}
      placeholder={settings?.saved?.includes(key) ? "Saved" : undefined}
      onChange={event=>set(key,event.target.value)} />
  </label>;
  return <details className="row" id="connection-zoho-mail" open={open || undefined}
    onToggle={event=>{ if (event.currentTarget.open && !unavailable && !settings && !busy) void run(load); }}>
    <summary>Zoho Mail <small>{unavailable ? "Unavailable" : mailbox?.connected ? "Verified" :
      settings?.enabled && settings.status === "configured" ? "Configured" : "Search and read mail"}</small></summary>
    {unavailable && <p>The Zoho connector needs to be installed on this instance.</p>}
    {error && <p role="alert">{error}</p>}
    {!unavailable && !settings && !busy && <button type="button" onClick={()=>void run(load)}>Open settings</button>}
    {settings && <form onSubmit={event=>{event.preventDefault();void run(()=>save(true));}}>
      <fieldset disabled={busy || settings.status === "locked"}>
        <label>Data center<select value={values.region || "us"} onChange={event=>set("region",event.target.value)}>
          {regions.map(([value,label])=><option key={value} value={value}>{label}</option>)}
        </select></label>
        <p>Use a Zoho Self Client with read access to accounts, folders, and messages. <a href="https://www.zoho.com/developer/oauth/self-client/authorization-code-flow.html" target="_blank" rel="noreferrer">Zoho setup instructions</a></p>
        {secret("client_id","Client ID")}
        {secret("client_secret","Client secret")}
        <label>Authorization method<select value={mode} onChange={event=>setMode(event.target.value)}>
          <option value="code">Authorization code</option>
          <option value="refresh_token">Refresh token</option>
        </select></label>
        {secret(mode,mode === "code" ? "Authorization code" : "Refresh token")}
        {!!mailbox?.mailboxes?.length && <label>Mailbox<select value={values.mailbox || ""} onChange={event=>set("mailbox",event.target.value)}>
          <option value="">Automatic</option>
          {mailbox.mailboxes.map(item=><option key={item.id} value={item.id}>{item.label}</option>)}
        </select></label>}
        {mailbox?.error && <p role="status">{mailbox.error}</p>}
        <button type="submit">Save and verify</button>{" "}
        {settings.enabled && <button type="button" className="secondary" onClick={()=>void run(()=>save(false))}>Disable</button>}
      </fieldset>
    </form>}
  </details>;
}

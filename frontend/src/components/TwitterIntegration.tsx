import { useEffect, useState, type FormEvent } from "react";
import { api } from "../api/client";
import { Icon } from "../lib/icons";
import { IntegrationPanel } from "./IntegrationPanel";

const base = "/api/integrations/twitter";
const callbackPath = base + "/callback";
const button = "rounded-lg border border-line px-3 py-2 text-sm font-medium disabled:opacity-50";
const input = "block w-full rounded-lg border border-line bg-canvas px-3 py-2 text-sm";

type Setup = { client_id: string; redirect_uri: string; revision: number; configured: boolean; secret_configured: boolean };
type Connection = { connected: boolean; login?: string; pending?: boolean; authorization_error?: string; needs_verification?: boolean };

export function TwitterIntegration() {
  const [opened, setOpened] = useState(false);
  const [status, setStatus] = useState("Configure");
  return <IntegrationPanel name="X (Twitter)" description="Read profiles, posts and mentions on X"
    connected={status === "Connected"} attention={status === "Connected" ? undefined : status}
    onOpen={() => setOpened(true)} icon={<Icon.Globe size={23} />}>
    {opened && <TwitterSettings onStatus={setStatus} />}
  </IntegrationPanel>;
}

export function TwitterSettings({ onBack, onStatus }: { onBack?: () => void; onStatus?: (status: string) => void }) {
  const loopback = ["localhost", "127.0.0.1", "[::1]"].includes(window.location.hostname);
  const secure = loopback || window.location.protocol === "https:";
  const suggestedCallback = (secure ? window.location.origin : "http://localhost:5173") + callbackPath;
  const [setup, setSetup] = useState<Setup>();
  const [connection, setConnection] = useState<Connection>();
  const [client, setClient] = useState("");
  const [secret, setSecret] = useState("");
  const [redirect, setRedirect] = useState(suggestedCallback);
  const [authorization, setAuthorization] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [reload, setReload] = useState(0);

  useEffect(() => {
    const control = new AbortController();
    setBusy(true);
    setError("");
    void Promise.all([
      api<Setup>(base + "/setup", { signal: control.signal }),
      api<Connection>(base, { signal: control.signal }),
    ]).then(([settings, status]) => {
      if (control.signal.aborted) return;
      setSetup(settings);
      setClient(settings.client_id);
      setRedirect(settings.redirect_uri || suggestedCallback);
      setConnection(status);
      onStatus?.(status.connected ? "Connected" : "Needs setup");
    }).catch((reason: unknown) => {
      if (!control.signal.aborted) setError(String(reason instanceof Error ? reason.message : reason));
    }).finally(() => { if (!control.signal.aborted) setBusy(false); });
    return () => control.abort();
  }, [reload, suggestedCallback, onStatus]);

  useEffect(() => {
    if (!authorization) return;
    const control = new AbortController();
    const timer = window.setInterval(() => {
      void api<Connection>(base, { signal: control.signal }).then(status => {
        if (control.signal.aborted) return;
        setConnection(status);
        if (status.authorization_error) {
          setError(status.authorization_error);
          setAuthorization("");
        } else if (status.connected && !status.pending) {
          setAuthorization("");
          onStatus?.("Connected");
        }
      }).catch((reason: unknown) => {
        if (control.signal.aborted) return;
        setError(String(reason instanceof Error ? reason.message : reason));
        setAuthorization("");
      });
    }, 2000);
    const deadline = window.setTimeout(() => {
      setAuthorization("");
      setError("The X authorization window expired. Connect again.");
    }, 600_000);
    return () => { control.abort(); window.clearInterval(timer); window.clearTimeout(deadline); };
  }, [authorization, onStatus]);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError("");
    try { await action(); }
    catch (reason) { setError(reason instanceof Error ? reason.message : String(reason)); }
    finally { setBusy(false); }
  }

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!setup) return;
    await run(async () => {
      const saved = await api<Setup>(base + "/setup", {
        method: "PUT",
        body: JSON.stringify({ client_id: client, redirect_uri: redirect, client_secret: secret, expected_revision: setup.revision }),
      });
      setSetup(saved);
      setSecret("");
      setConnection(await api<Connection>(base));
    });
  }

  const status = connection?.connected ? `Connected${connection.login ? ` as @${connection.login}` : ""}`
    : connection?.needs_verification ? "Needs verification" : "Needs setup";

  return <section className="space-y-4 text-sm" aria-label="X (Twitter) settings">
    {onBack && <div className="flex items-center gap-3">
      <button type="button" className={button} onClick={onBack}>Back</button>
      <h3 className="font-semibold">X (Twitter)</h3>
    </div>}
    <p role="status">{connection ? status : busy ? "Loading…" : "Connection unavailable"}</p>
    {error && <div role="alert" className="text-sm text-red-400">{error}{" "}
      <button type="button" className="underline" onClick={() => setReload(value => value + 1)}>Reload</button>
    </div>}
    {!secure && <p>Open <a className="underline" href="http://localhost:5173">Kageha on localhost</a> in a browser on the remote Mac to configure this connection.</p>}
    <p className="text-muted">In the <a href="https://developer.x.com/en/portal/dashboard" target="_blank" rel="noreferrer" className="underline">X Developer Console</a>, enable OAuth 2.0 user authentication and register the callback URL below. Use the OAuth 2.0 Client ID. Native apps use a Client ID alone. Web apps use a Client ID and secret.</p>
    <form className="space-y-3" onSubmit={event => { void save(event); }}>
      <fieldset className="space-y-3" disabled={!secure || !setup || busy || !!authorization}>
        <label className="block">Callback URL<input className={input} value={redirect} required onChange={event => setRedirect(event.target.value)} /></label>
        <label className="block">OAuth 2.0 Client ID<input className={input} value={client} required autoComplete="off" onChange={event => setClient(event.target.value)} /></label>
        <label className="block">OAuth 2.0 Client secret <span className="text-muted">{setup?.secret_configured ? "(saved)" : "(web apps)"}</span>
          <input className={input} type="password" value={secret} autoComplete="new-password" onChange={event => setSecret(event.target.value)} /></label>
        <button type="submit" className={button}>Save OAuth settings</button>
      </fieldset>
    </form>
    <div className="flex flex-wrap gap-2">
      <button type="button" className={button} disabled={!secure || !setup?.configured || busy || !!authorization}
        onClick={() => void run(async () => {
          const response = await api<{ authorization_url: string }>(base + "/connect", { method: "POST", body: "{}" });
          const location = new URL(response.authorization_url);
          if (!["https://x.com", "https://twitter.com"].includes(location.origin)) throw Error("Unexpected X authorization address.");
          setAuthorization(location.href);
        })}>{connection?.connected ? "Reconnect X" : "Connect X"}</button>
      {authorization && <a className={button} href={authorization} target="_blank" rel="noreferrer">Continue at X</a>}
      {connection?.needs_verification && <button type="button" className={button} disabled={!secure || busy}
        onClick={() => void run(async () => {
          const checked = await api<Connection>(base + "/check", { method: "POST", body: "{}" });
          setConnection(checked);
          if (checked.connected) onStatus?.("Connected");
        })}>Verify account</button>}
      {connection?.connected && <button type="button" className={button} disabled={!secure || busy || !!authorization}
        onClick={() => void run(async () => { await api(base, { method: "DELETE" }); setConnection(await api<Connection>(base)); onStatus?.("Needs setup"); })}>Disconnect</button>}
    </div>
    <p className="text-muted">Kageha can read profiles, recent posts and mentions. X API usage may require credits.</p>
  </section>;
}

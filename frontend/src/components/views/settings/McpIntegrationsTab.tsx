import { useState, type ReactNode } from "react";
import { ChevronRight, Plus, Tag } from "lucide-react";
import { api } from "../../../lib/api";
import type { Row } from "./settingsState";
import { Button, ConfirmButton, Field, ResourceSection, Toggle } from "./shared";
import { inputClass, object, post, rows, send, text, useAction, useResource } from "./settingsState";

const MULTI_ACCOUNT_PROVIDERS = new Set(["gmail", "google-calendar", "google-drive", "github"]);

function accountPath(providerId: string, accountId: string) {
  const p = encodeURIComponent(providerId);
  return accountId === providerId ? `/api/integrations/${p}` : `/api/integrations/${p}/accounts/${encodeURIComponent(accountId)}`;
}

function accountEmail(row: Row) {
  return text(row.email) || text(row.account_email) || text(row.login) || text(row.account_id);
}

async function startOAuth(path: string, body: Record<string, unknown> = {}) {
  const res = await post(path, body);
  const url = text(res.sign_in_url) || text(res.authorization_url);
  if (url) window.open(url, "_blank", "noopener,noreferrer");
}

const makeMutate = (action: ReturnType<typeof useAction>, refresh: () => Promise<void>) =>
  (fn: () => Promise<unknown>, message: string) =>
    void action.run(async () => {
      await fn();
      await refresh();
    }, message);

function ConnectionRow({ name, ready, status, detail, children }: { name: string; ready: boolean; status: string; detail?: string; children: ReactNode }) {
  return (
    <li className="py-1">
      <details className="group/connection">
        <summary className="flex cursor-pointer items-center gap-2 py-2 text-sm">
          <ChevronRight size={14} className="shrink-0 text-[var(--text-muted)] group-open/connection:rotate-90" />
          <span aria-hidden="true" className={`h-2 w-2 shrink-0 rounded-full ${ready ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />
          <span className="min-w-0 flex-1"><span className="block font-medium">{name}</span><span className="block truncate text-control text-[var(--text-secondary)]">{status}{detail ? ` · ${detail}` : ""}</span></span>
        </summary>
        <div className="space-y-3 pb-3 pl-4">{children}</div>
      </details>
    </li>
  );
}

function RowSearch({ count, value, onChange, label }: { count: number; value: string; onChange: (value: string) => void; label: string }) {
  return count > 6 || value ? <input type="search" aria-label={label} placeholder={label} className={inputClass} value={value} onChange={(e) => onChange(e.target.value)} /> : null;
}
const matches = (row: Row, query: string) => JSON.stringify(row).toLowerCase().includes(query.trim().toLowerCase());

function McpServers() {
  const resource = useResource(api.getMcpServers);
  const action = useAction();
  const mutate = makeMutate(action, resource.refresh);
  const [adding, setAdding] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [form, setForm] = useState({ name: "", transport: "http", endpoint: "", args: "[]" });
  const servers = rows(resource.data?.servers);
  const [search, setSearch] = useState("");

  return (
    <ResourceSection
      title="MCP servers"
      description="Connect tools over HTTP or a local process. New servers start disabled."
      resource={resource}
      action={action}
      empty={!servers.length ? "No MCP servers yet. Add a server to make its tools available." : undefined}
      footer={
        <>
          <Button onClick={() => setAdding(!adding)} disabled={action.busy} aria-expanded={adding}>
            {adding ? "Cancel" : "Add MCP server"}
          </Button>
          {adding && (
            <form
              className="space-y-3 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-4"
              onSubmit={(e) => {
                e.preventDefault();
                mutate(async () => {
                  let argumentsList: string[] = [];
                  if (form.transport === "stdio") {
                    const parsed: unknown = JSON.parse(form.args);
                    if (!Array.isArray(parsed) || parsed.some((a) => typeof a !== "string")) {
                      throw new Error("Arguments must be a JSON array of strings.");
                    }
                    argumentsList = parsed as string[];
                  }
                  const trimmed = form.name.trim();
                  if (servers.some((s) => (text(s.name) || text(s.id)) === trimmed)) {
                    throw new Error("A server with that name already exists.");
                  }
                  await post("/api/mcp", {
                    name: trimmed,
                    transport: form.transport,
                    enabled: false,
                    ...(form.transport === "stdio"
                      ? { command: form.endpoint.trim(), args: argumentsList, sandbox: { read_roots: [], write_roots: [], hidden_roots: [], network: false } }
                      : { url: form.endpoint.trim() }),
                  });
                  setAdding(false);
                  setForm((f) => ({ ...f, name: "", endpoint: "", args: "[]" }));
                }, "MCP server added. Enable it when you are ready to connect.");
              }}
            >
              <Field label="Server name">
                <input className={inputClass} value={form.name} onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))} placeholder="my-server" required pattern="[a-zA-Z0-9_-]+" maxLength={64} disabled={action.busy} />
              </Field>
              <Field label="Transport">
                <select className={inputClass} value={form.transport} disabled={action.busy} onChange={(e) => setForm((f) => ({ ...f, transport: e.target.value, endpoint: "" }))}>
                  <option value="http">HTTP</option>
                  <option value="stdio">Local process (stdio)</option>
                </select>
              </Field>
              <Field label={form.transport === "stdio" ? "Command" : "Server URL"}>
                <input className={inputClass} type={form.transport === "stdio" ? "text" : "url"} value={form.endpoint} onChange={(e) => setForm((f) => ({ ...f, endpoint: e.target.value }))} placeholder={form.transport === "stdio" ? "/path/to/mcp-server" : "https://example.com/mcp"} required disabled={action.busy} />
              </Field>
              {form.transport === "stdio" && (
                <Field label="Arguments (JSON array)">
                  <input className={inputClass} value={form.args} onChange={(e) => setForm((f) => ({ ...f, args: e.target.value }))} placeholder={'["--port", "3000"]'} disabled={action.busy} />
                </Field>
              )}
              <Button type="submit" disabled={action.busy || resource.loading || Boolean(resource.error)}>
                {action.busy ? "Adding…" : "Add server"}
              </Button>
            </form>
          )}
        </>
      }
    >
      <RowSearch count={servers.length} value={search} onChange={setSearch} label="Search MCP servers" />
      <ul className="divide-y divide-[var(--border)]">
        {servers.filter((row) => matches(row, search)).map((server) => {
          const id = text(server.name) || text(server.id);
          const managed = server.editable === false || Array.isArray(server.extension_fields);
          const oauthRequired = server.oauth_required === true || text(server.auth_mode) === "oauth" || text(server.oauth_status) === "pending";
          return (
            <ConnectionRow key={id} name={id} ready={server.enabled === true && server.connected === true}
              status={server.enabled !== true ? "Disabled" : server.connected === true ? "Connected" : "Not connected"} detail={text(server.transport)}>
              <p className="break-all text-control text-[var(--text-secondary)]">{text(server.url) || text(server.command)}</p>
              {managed && <p className="text-control text-[var(--text-muted)]">Managed by its extension settings.</p>}
              <div className="flex flex-wrap items-center gap-2">
                <Button disabled={action.busy || resource.loading} onClick={() => mutate(() => post("/api/mcp/test", { name: id }), `${id} connection check succeeded.`)}>Test</Button>
                {oauthRequired && (
                  <Button
                    disabled={action.busy || resource.loading}
                    onClick={() => mutate(() => startOAuth("/api/mcp/oauth/start", { name: id, ...(typeof server.revision === "number" ? { expected_revision: server.revision } : {}) }), `Started OAuth sign-in for ${id}.`)}
                  >
                    Sign in
                  </Button>
                )}
                {!managed && (
                  <ConfirmButton
                    active={confirmDelete === id}
                    disabled={action.busy}
                    label="Remove"
                    confirmLabel="Confirm delete"
                    onStart={() => setConfirmDelete(id)}
                    onCancel={() => setConfirmDelete(null)}
                    onConfirm={() => mutate(async () => { await send("DELETE", `/api/mcp/${encodeURIComponent(id)}`); setConfirmDelete(null); }, `Removed MCP server ${id}.`)}
                  />
                )}
                <Toggle
                  label={`Enable ${id}`}
                  checked={server.enabled === true}
                  disabled={action.busy || resource.loading || managed}
                  onChange={() => mutate(() => send("PUT", "/api/mcp", { name: id, enabled: server.enabled !== true, expected_revision: server.revision }), `${id} ${server.enabled === true ? "disabled" : "enabled"}.`)}
                />
              </div>
            </ConnectionRow>
          );
        })}
      </ul>
    </ResourceSection>
  );
}

function Integrations() {
  const resource = useResource(api.getIntegrations);
  const action = useAction();
  const mutate = makeMutate(action, resource.refresh);
  const [confirmDisconnect, setConfirmDisconnect] = useState<string | null>(null);
  const [renaming, setRenaming] = useState<{ key: string; value: string } | null>(null);
  const [addingGithub, setAddingGithub] = useState(false);
  const [githubToken, setGithubToken] = useState("");
  const [search, setSearch] = useState("");
  const source = resource.data?.integrations ?? resource.data?.providers;
  const integrations: Row[] = Array.isArray(source)
    ? rows(source)
    : Object.entries(object(source)).map(([id, value]) => ({ ...object(value), id }));

  return (
    <ResourceSection
      title="OAuth integrations"
      description="Authorize services like Gmail, Google Calendar, Google Drive, and GitHub. Connect multiple accounts per provider and label them (e.g. Personal, Work)."
      resource={resource}
      action={action}
      empty={!integrations.length ? "No OAuth integrations reported by this host." : undefined}
    >
      <RowSearch count={integrations.length} value={search} onChange={setSearch} label="Search integrations" />
      <ul className="divide-y divide-[var(--border)]">
        {integrations.filter((row) => matches(row, search)).map((integration, index) => {
          const id = text(integration.id, String(index));
          const label = text(integration.name) || text(integration.label) || id;
          const multi = MULTI_ACCOUNT_PROVIDERS.has(id);
          const extras = multi ? rows(integration.accounts) : [];
          const primaryVisible = integration.connected === true || integration.pending === true || integration.needs_verification === true || Boolean(accountEmail(integration)) || extras.length === 0;
          const accounts: Row[] = [
            ...(primaryVisible ? [{ ...integration, id }] : []),
            ...extras.map((a, i) => ({ ...a, id: text(a.id, `${id}-${i + 1}`) })),
          ];
          const connectedList = accounts.filter((a) => a.connected === true);
          const anyPending = accounts.some((a) => a.pending === true);
          const summaryStatus = connectedList.length > 1
            ? `${connectedList.length} accounts connected`
            : connectedList.length === 1
              ? "Connected"
              : anyPending ? "Authorization pending" : "Not connected";
          const summaryDetail = connectedList
            .map((a) => {
              const em = accountEmail(a);
              const tag = text(a.label);
              return tag && em ? `${tag} (${em})` : tag || em;
            })
            .filter(Boolean)
            .join(", ");

          return (
            <ConnectionRow key={id} name={label} ready={connectedList.length > 0} status={summaryStatus} detail={summaryDetail}>
              <div className="space-y-2">
                {accounts.map((acc) => {
                  const accId = text(acc.id, id);
                  const base = accountPath(id, accId);
                  const connected = acc.connected === true;
                  const pending = acc.pending === true;
                  const email = accountEmail(acc);
                  const tag = text(acc.label);
                  const err = text(acc.authorization_error) || text(acc.error);
                  const revision = typeof acc.revision === "number" ? acc.revision : undefined;
                  const confirmKey = `${id}:${accId}`;
                  const isRenaming = renaming?.key === confirmKey;

                  return (
                    <div key={accId} className="space-y-2 rounded-lg border border-[var(--border)] bg-[var(--bg-subtle)] p-2.5">
                      {(multi || email || tag) && (
                        <div className="flex flex-wrap items-center gap-1.5 text-xs">
                          <span aria-hidden="true" className={`h-1.5 w-1.5 shrink-0 rounded-full ${connected ? "bg-[var(--success)]" : pending ? "bg-[var(--warning)]" : "bg-[var(--text-muted)]"}`} />
                          {tag && <span className="rounded bg-[var(--accent-soft)] px-1.5 py-0.5 font-medium text-[var(--accent)]">{tag}</span>}
                          <span className="font-medium text-[var(--text)]">{email || (accId === id ? "Primary account" : accId)}</span>
                          <span className="text-[var(--text-muted)]">· {pending ? "Authorization pending" : connected ? "Connected" : "Not connected"}</span>
                        </div>
                      )}
                      {err && <p className="break-words text-control text-[var(--danger)]">{err}</p>}
                      {isRenaming ? (
                        <form
                          className="flex flex-wrap items-center gap-2"
                          onSubmit={(e) => {
                            e.preventDefault();
                            mutate(async () => {
                              await send("PUT", `${base}/label`, { label: renaming.value.trim() });
                              setRenaming(null);
                            }, `Saved label for ${email || label}.`);
                          }}
                        >
                          <input
                            aria-label={`Label for ${email || label}`}
                            className={`${inputClass} max-w-[200px]`}
                            value={renaming.value}
                            onChange={(e) => setRenaming({ key: confirmKey, value: e.target.value })}
                            placeholder="e.g. Personal, Work"
                            maxLength={64}
                            disabled={action.busy}
                          />
                          <Button type="submit" disabled={action.busy}>Save label</Button>
                          <Button type="button" onClick={() => setRenaming(null)} disabled={action.busy}>Cancel</Button>
                        </form>
                      ) : (
                        <div className="flex flex-wrap items-center gap-2">
                          {!connected ? (
                            <Button disabled={action.busy || resource.loading} onClick={() => mutate(() => startOAuth(`${base}/connect`), `Opened authorization for ${label}. Refresh once complete.`)}>
                              {pending ? "Resume sign-in" : "Connect"}
                            </Button>
                          ) : (
                            <>
                              <Button disabled={action.busy || resource.loading} onClick={() => mutate(() => post(`${base}/check`), `${email || label} connection verified.`)}>Verify</Button>
                              {multi && (
                                <Button disabled={action.busy || resource.loading} onClick={() => setRenaming({ key: confirmKey, value: tag })}>
                                  <Tag size={11} /> {tag ? "Rename" : "Label"}
                                </Button>
                              )}
                              <ConfirmButton
                                active={confirmDisconnect === confirmKey}
                                disabled={action.busy}
                                label="Disconnect"
                                confirmLabel="Confirm disconnect"
                                onStart={() => setConfirmDisconnect(confirmKey)}
                                onCancel={() => setConfirmDisconnect(null)}
                                onConfirm={() => mutate(async () => {
                                  await send("DELETE", base, revision !== undefined ? { expected_revision: revision } : {});
                                  setConfirmDisconnect(null);
                                }, `Disconnected ${email || label}.`)}
                              />
                            </>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>

              {multi && (connectedList.length > 0 || anyPending) && (
                id === "github" ? (
                  <div className="space-y-2">
                    <Button disabled={action.busy || resource.loading} onClick={() => setAddingGithub((v) => !v)}>
                      <Plus size={12} /> {addingGithub ? "Cancel" : `Add another ${label} account`}
                    </Button>
                    {addingGithub && (
                      <form
                        className="space-y-2 rounded-lg border border-[var(--border-strong)] bg-[var(--bg-subtle)] p-3"
                        onSubmit={(e) => {
                          e.preventDefault();
                          mutate(async () => {
                            await post(`/api/integrations/${encodeURIComponent(id)}/accounts`, { token: githubToken.trim() });
                            setGithubToken("");
                            setAddingGithub(false);
                          }, `Added ${label} account.`);
                        }}
                      >
                        <Field label="Personal access token">
                          <input type="password" className={inputClass} value={githubToken} onChange={(e) => setGithubToken(e.target.value)} placeholder="ghp_…" required disabled={action.busy} />
                        </Field>
                        <div className="flex flex-wrap items-center gap-2">
                          <Button type="submit" disabled={action.busy || !githubToken.trim()}>Add token account</Button>
                          <Button type="button" disabled={action.busy} onClick={() => mutate(async () => {
                            await startOAuth(`/api/integrations/${encodeURIComponent(id)}/accounts`, { device: true });
                            setAddingGithub(false);
                          }, `Started sign-in for another ${label} account.`)}>
                            Sign in with GitHub
                          </Button>
                        </div>
                      </form>
                    )}
                  </div>
                ) : (
                  <Button
                    disabled={action.busy || resource.loading}
                    onClick={() => mutate(() => startOAuth(`/api/integrations/${encodeURIComponent(id)}/accounts`), `Opened authorization for another ${label} account. Refresh once complete.`)}
                  >
                    <Plus size={12} /> Add another {label} account
                  </Button>
                )
              )}
            </ConnectionRow>
          );
        })}
      </ul>
    </ResourceSection>
  );
}

function Channels() {
  const resource = useResource(api.getChannels);
  const action = useAction();
  const mutate = makeMutate(action, resource.refresh);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState({ botToken: "", allowedUsers: "", allowAll: false });
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null);
  const channels = rows(resource.data?.channels);
  const [search, setSearch] = useState("");

  return (
    <ResourceSection
      title="Channels"
      description="Connect Telegram or messaging gateways for remote access."
      resource={resource}
      action={action}
      empty={!channels.length ? "No messaging channels available on this host." : undefined}
    >
      <RowSearch count={channels.length} value={search} onChange={setSearch} label="Search channels" />
      <ul className="divide-y divide-[var(--border)]">
        {channels.filter((row) => matches(row, search)).map((channel) => {
          const id = text(channel.id);
          const name = text(channel.name) || id;
          const status = object(channel.status);
          const connected = status.connected === true || channel.personal_linked === true;
          const configured = status.configured === true;
          const revision = typeof status.revision === "number" ? status.revision : undefined;
          const isTelegram = id === "telegram";
          const isEditing = editingId === id;

          return (
            <ConnectionRow key={id} name={name} ready={connected}
              status={connected ? "Connected" : configured ? "Configured · offline" : "Not configured"} detail={text(channel.tagline)}>
              {text(status.error) && <p className="break-words text-control text-[var(--danger)]">{text(status.error)}</p>}
              <div className="flex flex-wrap items-center gap-2">
                  {isTelegram && (
                    <Button
                      disabled={action.busy}
                      onClick={() => {
                        if (isEditing) return setEditingId(null);
                        setEditingId(id);
                        setForm({ botToken: "", allowedUsers: text(status.allowed_users), allowAll: status.allow_all_users === true });
                      }}
                    >
                      {isEditing ? "Close" : configured ? "Configure" : "Set up"}
                    </Button>
                  )}
                  {configured && (
                    <>
                      <Button
                        disabled={action.busy}
                        onClick={() => void action.run(async () => {
                          const res = await post(`/api/channels/${encodeURIComponent(id)}/check`);
                          await resource.refresh();
                          if (res.ok === false && text(res.detail)) throw new Error(text(res.detail));
                        }, `${name} check complete.`)}
                      >
                        Check
                      </Button>
                      <ConfirmButton
                        active={confirmRemove === id}
                        disabled={action.busy}
                        label="Disconnect"
                        confirmLabel="Confirm remove"
                        onStart={() => setConfirmRemove(id)}
                        onCancel={() => setConfirmRemove(null)}
                        onConfirm={() => mutate(async () => {
                          await send("DELETE", `/api/channels/${encodeURIComponent(id)}`, revision !== undefined ? { expected_revision: revision } : {});
                          setConfirmRemove(null);
                          setEditingId(null);
                        }, `Disconnected ${name}.`)}
                      />
                    </>
                  )}
                </div>

              {isEditing && (
                <form
                  className="space-y-3 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-4"
                  onSubmit={(e) => {
                    e.preventDefault();
                    mutate(async () => {
                      await send("PUT", `/api/channels/${encodeURIComponent(id)}`, {
                        enabled: true,
                        allow_all_users: form.allowAll,
                        allowed_users: form.allowedUsers.trim(),
                        ...(isTelegram && form.botToken.trim() ? { bot_token: form.botToken.trim() } : {}),
                        ...(revision !== undefined ? { expected_revision: revision } : {}),
                      });
                      setEditingId(null);
                    }, `${name} settings saved.`);
                  }}
                >
                  {isTelegram && (
                    <Field label="Telegram bot token">
                      <input type="password" className={inputClass} value={form.botToken} onChange={(e) => setForm((f) => ({ ...f, botToken: e.target.value }))} placeholder={configured ? "Leave blank to keep existing token" : "123456:ABC-DEF…"} required={!configured} disabled={action.busy} />
                    </Field>
                  )}
                  <Field label="Allowed sender IDs (comma-separated)">
                    <input className={inputClass} value={form.allowedUsers} onChange={(e) => setForm((f) => ({ ...f, allowedUsers: e.target.value }))} placeholder="123456789" required={!form.allowAll} disabled={action.busy || form.allowAll} />
                  </Field>
                  <label className="flex items-center gap-2 text-control text-[var(--text-secondary)]">
                    <input type="checkbox" checked={form.allowAll} onChange={(e) => setForm((f) => ({ ...f, allowAll: e.target.checked }))} className="h-3.5 w-3.5 accent-[var(--accent)]" />
                    Allow all senders (not recommended on public bots)
                  </label>
                  <Button type="submit" disabled={action.busy}>{action.busy ? "Saving…" : "Save channel"}</Button>
                </form>
              )}
            </ConnectionRow>
          );
        })}
      </ul>
    </ResourceSection>
  );
}

export function McpIntegrationsTab() {
  return (
    <div className="space-y-7">
      <McpServers />
      <Integrations />
      <Channels />
    </div>
  );
}

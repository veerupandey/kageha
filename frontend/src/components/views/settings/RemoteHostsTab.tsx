import { useCallback, useState } from "react";
import { api } from "../../../lib/api";
import type { RemoteHost, RemoteTestReport } from "../../../lib/types";
import { Button, ConfirmButton, Field, ResourceSection, Status, Toggle } from "./shared";
import { inputClass, useAction, useResource } from "./settingsState";

interface HostForm {
  id: string;
  label: string;
  host: string;
  user: string;
  port: string;
  identity: string;
  workdir: string;
  host_public_key: string;
  host_fingerprint: string;
  enable_desktop: boolean;
  enable_browser: boolean;
  enable_jobs: boolean;
}

const EMPTY_FORM: HostForm = {
  id: "", label: "", host: "", user: "", port: "22", identity: "", workdir: "",
  host_public_key: "", host_fingerprint: "", enable_desktop: true, enable_browser: true, enable_jobs: true,
};

const notifyRemoteChanged = () => {
  if (typeof window !== "undefined") window.dispatchEvent(new Event("kageha-remote-changed"));
};

const capLabel = (state?: string) => (state === "available" ? "ready" : state || "off");

export function RemoteHostsTab() {
  const load = useCallback(() => api.getRemote(), []);
  const resource = useResource(load);
  const action = useAction();
  const [editing, setEditing] = useState(false);
  const [form, setForm] = useState<HostForm>(EMPTY_FORM);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [reports, setReports] = useState<Record<string, RemoteTestReport>>({});
  const hosts = resource.data?.hosts ?? [];

  const openAdd = () => { setForm(EMPTY_FORM); setEditing(true); };
  const openEdit = (h: RemoteHost) => {
    setForm({
      id: h.id, label: h.label || "", host: h.host, user: h.user || "", port: String(h.port || 22),
      identity: h.identity || "", workdir: h.workdir || "", host_public_key: "",
      host_fingerprint: h.host_fingerprint || "", enable_desktop: Boolean(h.enable_desktop),
      enable_browser: Boolean(h.enable_browser), enable_jobs: Boolean(h.enable_jobs),
    });
    setEditing(true);
  };

  const fetchHostKey = () => void action.run(async () => {
    const port = Number(form.port) || 22;
    const res = await api.scanRemoteHostKey(form.host.trim(), port);
    setForm((f) => ({ ...f, host_public_key: res.host_public_key, host_fingerprint: res.host_fingerprint }));
  }, "Host key fetched. Verify the fingerprint before saving.");

  const save = () => void action.run(async () => {
    await api.saveRemoteHost({
      ...(form.id ? { id: form.id } : {}),
      label: form.label.trim() || undefined,
      host: form.host.trim(),
      user: form.user.trim(),
      port: Number(form.port) || 22,
      identity: form.identity.trim(),
      workdir: form.workdir.trim(),
      ...(form.host_public_key.trim() ? { host_public_key: form.host_public_key.trim() } : {}),
      enable_desktop: form.enable_desktop,
      enable_browser: form.enable_browser || form.enable_desktop,
      enable_jobs: form.enable_jobs,
    });
    setEditing(false);
    setForm(EMPTY_FORM);
    await resource.refresh();
    notifyRemoteChanged();
  }, "Remote VM saved.");

  const testHost = (id: string) => void action.run(async () => {
    const res = await api.testRemoteHost({ host_id: id });
    setReports((prev) => ({ ...prev, [id]: res.report }));
    if (!res.ok) throw new Error(res.report.error || "Connection test failed");
  }, "Remote VM connected.");

  const removeHost = (id: string) => void action.run(async () => {
    await api.deleteRemoteHost(id);
    setConfirmDelete(null);
    await resource.refresh();
    notifyRemoteChanged();
  }, "Remote VM removed.");

  return (
    <div className="space-y-6">
      <ResourceSection
        title="Remote Linux VMs"
        description="Connect a remote Linux machine over SSH for shell, background jobs, browser, and live GUI desktop control. Select a saved VM from the thread header."
        resource={resource}
        action={action}
        empty={!hosts.length && !editing ? "No remote VMs configured yet. Add an SSH Linux host below, or ask Kageha in chat to prepare a fresh Ubuntu VM." : undefined}
        footer={!editing && <Button onClick={openAdd} disabled={action.busy}>Add remote VM</Button>}
      >
        {hosts.length > 0 && (
          <ul className="divide-y divide-[var(--border)]">
            {hosts.map((h) => {
              const rep = reports[h.id];
              const target = `${h.user ? `${h.user}@` : ""}${h.host}${h.port && h.port !== 22 ? `:${h.port}` : ""}`;
              const caps = [h.enable_desktop && "Desktop", h.enable_browser && "Browser", h.enable_jobs && "Jobs"].filter(Boolean).join(" · ") || "Shell & files";
              return (
                <li key={h.id} className="space-y-2 py-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="min-w-0">
                      <div className="flex items-center gap-2">
                        <span className="truncate text-sm font-medium">{h.label || h.host}</span>
                        {rep && <Status ready={rep.ok} label={rep.ok ? `${rep.uname || "Linux"} · ${rep.hostname || "ok"}` : "Failed"} />}
                      </div>
                      <p className="truncate text-control text-[var(--text-secondary)]">{target} · {caps}</p>
                      {h.host_fingerprint && <p className="truncate font-mono text-meta text-[var(--text-muted)]">{h.host_fingerprint}</p>}
                    </div>
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Button disabled={action.busy} onClick={() => testHost(h.id)}>Test</Button>
                      <Button disabled={action.busy} onClick={() => openEdit(h)}>Edit</Button>
                      <ConfirmButton
                        active={confirmDelete === h.id} disabled={action.busy}
                        label="Remove" confirmLabel="Confirm remove"
                        onConfirm={() => removeHost(h.id)} onStart={() => setConfirmDelete(h.id)} onCancel={() => setConfirmDelete(null)}
                      />
                    </div>
                  </div>
                  {rep && (
                    <p className="rounded-md bg-[var(--bg-subtle)] px-3 py-1.5 text-meta text-[var(--text-secondary)]">
                      Jobs: <strong>{capLabel(rep.jobs)}</strong> · Browser: <strong>{capLabel(rep.browser)}</strong> · Desktop: <strong>{capLabel(rep.desktop)}</strong>
                      {rep.error ? ` — ${rep.error}` : ""}
                    </p>
                  )}
                </li>
              );
            })}
          </ul>
        )}

        {editing && (
          <div className="space-y-4 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-4">
            <div className="grid gap-3 sm:grid-cols-2">
              <Field label="Name (optional)">
                <input className={inputClass} placeholder="Ubuntu Dev VM" value={form.label} onChange={(e) => setForm({ ...form, label: e.target.value })} />
              </Field>
              <Field label="Host or IP">
                <input className={inputClass} placeholder="34.41.19.55" value={form.host} onChange={(e) => setForm({ ...form, host: e.target.value })} />
              </Field>
              <Field label="SSH user">
                <input className={inputClass} placeholder="ubuntu" value={form.user} onChange={(e) => setForm({ ...form, user: e.target.value })} />
              </Field>
              <Field label="SSH port">
                <input className={inputClass} type="number" min={1} max={65535} value={form.port} onChange={(e) => setForm({ ...form, port: e.target.value })} />
              </Field>
              <Field label="Local SSH private key path">
                <input className={inputClass} placeholder="/Users/you/.ssh/id_ed25519" value={form.identity} onChange={(e) => setForm({ ...form, identity: e.target.value })} />
              </Field>
              <Field label="Remote workspace (optional)">
                <input className={inputClass} placeholder="$HOME/.kageha/work" value={form.workdir} onChange={(e) => setForm({ ...form, workdir: e.target.value })} />
              </Field>
            </div>
            <Field label="Trusted SSH host key (ssh-ed25519)">
              <div className="flex gap-2">
                <input
                  className={inputClass}
                  placeholder="ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA..."
                  value={form.host_public_key}
                  onChange={(e) => setForm({ ...form, host_public_key: e.target.value })}
                />
                <Button disabled={action.busy || !form.host.trim()} onClick={fetchHostKey}>Fetch key</Button>
              </div>
              {form.host_fingerprint && <span className="font-mono text-meta text-[var(--text-muted)]">Fingerprint: {form.host_fingerprint}</span>}
            </Field>
            <div className="grid gap-2 sm:grid-cols-3">
              {([
                ["enable_desktop", "Remote desktop", "X11 GUI + live panel"],
                ["enable_browser", "Remote browser", "Chromium over SSH"],
                ["enable_jobs", "Background jobs", "Persistent SSH jobs"],
              ] as const).map(([key, title, desc]) => (
                <div key={key} className="flex items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-2">
                  <div className="min-w-0">
                    <span className="block text-control font-medium text-[var(--text)]">{title}</span>
                    <span className="block text-meta text-[var(--text-muted)]">{desc}</span>
                  </div>
                  <Toggle checked={form[key]} disabled={action.busy} label={title} onChange={() => setForm((f) => ({ ...f, [key]: !f[key] }))} />
                </div>
              ))}
            </div>
            <div className="flex flex-wrap gap-2">
              <Button disabled={action.busy || !form.host.trim()} onClick={save}>Save VM</Button>
              <Button disabled={action.busy} onClick={() => { setEditing(false); setForm(EMPTY_FORM); }}>Cancel</Button>
            </div>
          </div>
        )}
      </ResourceSection>
      <p className="text-meta leading-relaxed text-[var(--text-muted)]">
        Tip: On a fresh Ubuntu/Debian VM, just tell Kageha in a local chat{" "}
        <code className="rounded bg-[var(--surface)] px-1 py-0.5 text-[var(--text-secondary)]">Prepare my Ubuntu VM at &lt;IP&gt; for Kageha remote desktop</code>{" "}
        with your SSH user and key path — Kageha will install the helper and return the host key to paste above.
      </p>
    </div>
  );
}

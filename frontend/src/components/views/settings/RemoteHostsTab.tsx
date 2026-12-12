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

const EMPTY: HostForm = {
  id: "", label: "", host: "", user: "", port: "22", identity: "", workdir: "",
  host_public_key: "", host_fingerprint: "", enable_desktop: true, enable_browser: true, enable_jobs: true,
};

const FIELDS: Array<[keyof HostForm, string, string, string?]> = [
  ["label", "Name (optional)", "Ubuntu Dev VM"],
  ["host", "Host or IP", "34.41.19.55"],
  ["user", "SSH user", "ubuntu"],
  ["port", "SSH port", "22", "number"],
  ["identity", "Local SSH private key path", "~/.ssh/id_ed25519"],
  ["workdir", "Remote workspace (optional)", "$HOME/.kageha/work"],
];

const CAPS: Array<["enable_desktop" | "enable_browser" | "enable_jobs", string, string]> = [
  ["enable_desktop", "Desktop", "X11 GUI & live panel"],
  ["enable_browser", "Browser", "Chromium over SSH"],
  ["enable_jobs", "Jobs", "Background SSH jobs"],
];

const SECONDARY_BTN = "border border-[var(--border-strong)] bg-[var(--bg)] text-[var(--text)]";

const notifyRemoteChanged = () => {
  if (typeof window !== "undefined") window.dispatchEvent(new Event("kageha-remote-changed"));
};

function CapBadge({ name, state }: { name: string; state?: string }) {
  const ready = state === "available";
  const warn = state === "setup required";
  const tone = ready ? "text-[var(--success)]" : warn ? "text-[var(--warning)]" : "text-[var(--text-muted)]";
  return <span className={tone}>{name}: <strong>{ready ? "ready" : state || "off"}</strong></span>;
}

export function RemoteHostsTab() {
  const load = useCallback(() => api.getRemote(), []);
  const resource = useResource(load);
  const action = useAction();
  const [editing, setEditing] = useState(false);
  const [form, setForm] = useState<HostForm>(EMPTY);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [reports, setReports] = useState<Record<string, RemoteTestReport>>({});
  const hosts = resource.data?.hosts ?? [];

  const openAdd = () => { setConfirmDelete(null); setForm(EMPTY); setEditing(true); };
  const openEdit = (h: RemoteHost) => {
    setConfirmDelete(null);
    setForm({
      id: h.id, label: h.label || "", host: h.host, user: h.user || "", port: String(h.port || 22),
      identity: h.identity || "", workdir: h.workdir || "", host_public_key: "",
      host_fingerprint: h.host_fingerprint || "", enable_desktop: Boolean(h.enable_desktop),
      enable_browser: Boolean(h.enable_browser), enable_jobs: Boolean(h.enable_jobs),
    });
    setEditing(true);
  };

  const fetchHostKey = () => void action.run(async () => {
    const res = await api.scanRemoteHostKey(form.host.trim(), Number(form.port) || 22);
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
    setForm(EMPTY);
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
        title="Saved VMs"
        description="Connect Linux machines over SSH for shell, jobs, browser, and GUI desktop control. Pick any saved VM in the thread header."
        resource={resource}
        action={action}
        empty={!hosts.length && !editing ? "No remote VMs configured yet. Add an SSH Linux host below, or ask Kageha in chat to prepare a fresh Ubuntu VM." : undefined}
        footer={!editing && <Button variant="primary" onClick={openAdd} disabled={action.busy}>Add remote VM</Button>}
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
                      <Button className={SECONDARY_BTN} disabled={action.busy} onClick={() => testHost(h.id)}>Test</Button>
                      <Button disabled={action.busy} onClick={() => openEdit(h)}>Edit</Button>
                      <ConfirmButton
                        active={confirmDelete === h.id} disabled={action.busy}
                        label="Remove" confirmLabel="Confirm remove"
                        onConfirm={() => removeHost(h.id)} onStart={() => setConfirmDelete(h.id)} onCancel={() => setConfirmDelete(null)}
                      />
                    </div>
                  </div>
                  {rep && (
                    <div className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-md bg-[var(--bg-subtle)] px-3 py-1.5 text-meta">
                      <CapBadge name="Jobs" state={rep.jobs} />
                      <CapBadge name="Browser" state={rep.browser} />
                      <CapBadge name="Desktop" state={rep.desktop} />
                      {rep.error && <span className="text-[var(--danger)]">{rep.error}</span>}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}

        {editing && (
          <div className="space-y-4 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-4">
            <div className="grid gap-3 sm:grid-cols-2">
              {FIELDS.map(([key, label, placeholder, type]) => (
                <Field key={key} label={label}>
                  <input
                    className={inputClass}
                    type={type}
                    min={type === "number" ? 1 : undefined}
                    max={type === "number" ? 65535 : undefined}
                    placeholder={placeholder}
                    value={String(form[key])}
                    onChange={(e) => setForm({ ...form, [key]: e.target.value })}
                  />
                </Field>
              ))}
            </div>
            <Field label="Trusted SSH host key (ssh-ed25519)">
              <div className="flex gap-2">
                <input
                  className={inputClass}
                  placeholder={form.id && form.host_fingerprint ? "Leave blank to keep pinned key" : "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA..."}
                  value={form.host_public_key}
                  onChange={(e) => setForm({ ...form, host_public_key: e.target.value })}
                />
                <Button className={SECONDARY_BTN} disabled={action.busy || !form.host.trim()} onClick={fetchHostKey}>Fetch key</Button>
              </div>
              {form.host_fingerprint && <span className="font-mono text-meta text-[var(--text-muted)]">Fingerprint: {form.host_fingerprint}</span>}
            </Field>
            <div className="grid gap-2 lg:grid-cols-3">
              {CAPS.map(([key, title, desc]) => (
                <div key={key} className="flex items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-2">
                  <div className="min-w-0">
                    <span className="block truncate text-control font-medium text-[var(--text)]">{title}</span>
                    <span className="block truncate text-meta text-[var(--text-muted)]">{desc}</span>
                  </div>
                  <Toggle
                    checked={form[key]}
                    disabled={action.busy}
                    label={title}
                    onChange={() => setForm((f) => {
                      const next = !f[key];
                      return { ...f, [key]: next, ...(key === "enable_desktop" && next ? { enable_browser: true } : {}) };
                    })}
                  />
                </div>
              ))}
            </div>
            <div className="flex flex-wrap gap-2">
              <Button variant="primary" disabled={action.busy || !form.host.trim()} onClick={save}>{form.id ? "Update VM" : "Save VM"}</Button>
              <Button disabled={action.busy} onClick={() => { setEditing(false); setForm(EMPTY); }}>Cancel</Button>
            </div>
          </div>
        )}
      </ResourceSection>
      <p className="text-meta leading-relaxed text-[var(--text-muted)]">
        Tip: On a fresh Ubuntu/Debian VM, tell Kageha in a local chat{" "}
        <code className="rounded bg-[var(--surface)] px-1 py-0.5 text-[var(--text-secondary)]">Prepare my Ubuntu VM at &lt;IP&gt; for Kageha remote desktop</code>{" "}
        with your SSH user and key path — Kageha will install the helper and return the host key.
      </p>
    </div>
  );
}

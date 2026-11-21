import { useState } from "react";
import { api } from "../../../lib/api";
import { useAppStore } from "../../../store/appStore";
import type { Row } from "./settingsState";
import { Button, ConfirmButton, Field, ResourceSection, Toggle } from "./shared";
import { inputClass, post, rows, send, text, useAction, useResource } from "./settingsState";

const buildSkillMarkdown = (name: string, description: string, body = "") =>
  `---\nname: ${name}\ndescription: ${JSON.stringify(description)}\n---\n\n${body ? `${body}\n` : ""}`;

const matches = (item: { name?: unknown; id?: unknown; description?: unknown }, query: string) =>
  `${text(item.name)} ${text(item.id)} ${text(item.description)}`.toLowerCase().includes(query);

type Resource<T> = ReturnType<typeof useResource<T>>;

function Skills({ query, resource }: { query: string; resource: Resource<Awaited<ReturnType<typeof api.getSkills>>> }) {
  const action = useAction();
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<{ name: string; content: string; revision: number } | null>(null);
  const [form, setForm] = useState({ name: "", description: "", instructions: "" });
  const skills = rows(resource.data?.skills);
  const filtered = skills.filter((skill) => matches(skill, query));
  if (query && !resource.loading && !resource.error && !filtered.length) return null;

  return (
    <ResourceSection
      title="Skills" aria-label="Skills"
      description="Reusable instructions the assistant can load for specific work. Archive a skill to stop offering it."
      resource={resource}
      action={action}
      empty={!skills.length ? "No skills yet. Create one with instructions for a recurring task." : undefined}
      footer={
        <>
          <Button disabled={action.busy} aria-expanded={creating} onClick={() => setCreating(!creating)}>
            {creating ? "Cancel" : "Create skill"}
          </Button>
          {creating && (
            <form
              className="space-y-3"
              onSubmit={(e) => {
                e.preventDefault();
                void action.run(async () => {
                  const trimmed = form.name.trim();
                  if (skills.some((s) => s.name === trimmed)) throw new Error("A skill with that name already exists.");
                  await post("/api/extensions/skills", {
                    name: trimmed,
                    action: "save",
                    content: buildSkillMarkdown(trimmed, form.description.trim(), form.instructions.trim()),
                    expected_revision: 0,
                  });
                  setCreating(false);
                  setForm({ name: "", description: "", instructions: "" });
                  await resource.refresh();
                }, "Skill created.");
              }}
            >
              <Field label="Skill name">
                <input className={inputClass} value={form.name} onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))} placeholder="weekly-review" required pattern="[a-z0-9]+(-[a-z0-9]+)*" maxLength={64} disabled={action.busy} />
              </Field>
              <Field label="When to use it">
                <input className={inputClass} value={form.description} onChange={(e) => setForm((f) => ({ ...f, description: e.target.value }))} required maxLength={1024} disabled={action.busy} />
              </Field>
              <Field label="Instructions">
                <textarea className={`${inputClass} min-h-32 resize-y`} value={form.instructions} onChange={(e) => setForm((f) => ({ ...f, instructions: e.target.value }))} required maxLength={50000} disabled={action.busy} />
              </Field>
              <Button type="submit" disabled={action.busy || resource.loading || Boolean(resource.error)}>
                {action.busy ? "Creating…" : "Create skill"}
              </Button>
            </form>
          )}
        </>
      }
    >
      <ul className="divide-y divide-[var(--border)]">
        {filtered.map((skill) => {
          const skillName = text(skill.name);
          const isEditing = editing?.name === skillName;
          return (
            <li key={skillName} className="space-y-2.5 py-3">
              <div className="flex items-center justify-between gap-4">
                <div className="min-w-0">
                  <p className="break-words text-sm font-medium">{skillName}</p>
                  <p title={text(skill.description)} className="mt-1 truncate text-control text-[var(--text-secondary)]">{text(skill.description)}</p>
                  {skill.archived === true && <p className="mt-1 text-control text-[var(--text-muted)]">Archived</p>}
                </div>
                <div className="flex shrink-0 items-center gap-2">
                  {skill.editable !== false && (
                    <Button
                      disabled={action.busy || resource.loading}
                      onClick={() => setEditing(isEditing ? null : {
                        name: skillName,
                        content: text(skill.content) || buildSkillMarkdown(skillName, text(skill.description)),
                        revision: typeof skill.revision === "number" ? skill.revision : 0,
                      })}
                    >
                      {isEditing ? "Cancel" : "Edit"}
                    </Button>
                  )}
                  <Toggle
                    label={`Enable skill ${skillName}`}
                    checked={skill.archived !== true}
                    disabled={action.busy || resource.loading || skill.editable === false}
                    onChange={() => void action.run(async () => {
                      await post("/api/extensions/skills", {
                        name: skill.name, action: skill.archived === true ? "restore" : "archive", expected_revision: skill.revision,
                      });
                      await resource.refresh();
                    }, `Skill ${skill.archived === true ? "restored" : "archived"}.`)}
                  />
                </div>
              </div>
              {isEditing && editing && (
                <form
                  className="space-y-2.5 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-3.5"
                  onSubmit={(e) => {
                    e.preventDefault();
                    void action.run(async () => {
                      await post("/api/extensions/skills", { name: editing.name, action: "save", content: editing.content, expected_revision: editing.revision });
                      setEditing(null);
                      await resource.refresh();
                    }, `Saved skill ${editing.name}.`);
                  }}
                >
                  <Field label="SKILL.md content">
                    <textarea className={`${inputClass} min-h-40 resize-y font-mono text-control`} value={editing.content} onChange={(e) => setEditing((p) => (p ? { ...p, content: e.target.value } : null))} required maxLength={50000} disabled={action.busy} />
                  </Field>
                  <Button type="submit" disabled={action.busy}>{action.busy ? "Saving…" : "Save skill"}</Button>
                </form>
              )}
            </li>
          );
        })}
      </ul>
    </ResourceSection>
  );
}

function Plugins({ query, resource, catalog, onHooksChanged }: {
  query: string; resource: Resource<Awaited<ReturnType<typeof api.getPlugins>>>;
  catalog: Resource<Awaited<ReturnType<typeof api.getPluginCatalog>>>; onHooksChanged: () => Promise<void>;
}) {
  const action = useAction();
  const [name, setName] = useState("");
  const [preview, setPreview] = useState<Row | null>(null);
  const plugins = rows(resource.data?.plugins);
  const filtered = plugins.filter((plugin) => matches(plugin, query));
  const catalogItems = rows(catalog.data?.plugins ?? catalog.data?.items).filter((item) => matches(item, query));
  if (query && !resource.loading && !resource.error && !catalog.loading && !catalog.error && !filtered.length && !catalogItems.length) return null;

  return (
    <ResourceSection
      title="Plugins" aria-label="Plugins"
      description="Installed packages can include skills, agents, tools, and hooks. Review a package before installing it."
      resource={resource}
      action={action}
      empty={!plugins.length ? "No plugins installed. Pick from the catalog or preview a plugin by name below." : undefined}
      footer={
        <>
          {catalogItems.length > 0 && (
            <div className="space-y-1.5">
              <p className="text-control font-medium text-[var(--text-secondary)]">Available catalog</p>
              <div className="flex flex-wrap gap-1.5">
                {catalogItems.slice(0, 12).map((item) => {
                  const pname = text(item.name) || text(item.id);
                  if (!pname) return null;
                  return (
                    <button key={pname} type="button" disabled={action.busy} onClick={() => { setName(pname); setPreview(null); }} title={text(item.description) || pname} className="rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1 text-control text-[var(--text-secondary)] transition hover:border-[var(--border-strong)] hover:text-[var(--text)]">
                      {pname}
                    </button>
                  );
                })}
              </div>
            </div>
          )}
          <form
            className="space-y-3"
            onSubmit={(e) => {
              e.preventDefault();
              void action.run(async () => {
                setPreview(null);
                const result = await post("/api/plugins/preview", { name: name.trim() });
                if (!text(result.preview_id)) throw new Error("The host did not return an installable preview.");
                setPreview(result);
              }, "Plugin preview ready for review.");
            }}
          >
            <Field label="Official plugin name">
              <input className={inputClass} value={name} onChange={(e) => { setName(e.target.value); setPreview(null); }} placeholder="Plugin name" required pattern="[a-zA-Z0-9_-]+" maxLength={64} disabled={action.busy} />
            </Field>
            <Button type="submit" disabled={action.busy}>{action.busy ? "Working…" : "Preview plugin"}</Button>
          </form>
          {preview && (
            <div className="space-y-3 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-subtle)] p-4">
              <p className="text-sm font-semibold">Review {text(preview.name)}</p>
              <p className="text-control text-[var(--text-secondary)]">
                Source: {text(preview.source)} · commit {text(preview.commit).slice(0, 12)}
              </p>
              <p className="text-sm text-[var(--text-secondary)]">
                {rows(preview.skills).length} skills, {rows(preview.agents).length} agents, {rows(preview.mcp).length} MCP servers, {rows(preview.hooks).length} hooks.
              </p>
              <details>
                <summary className="cursor-pointer text-sm text-[var(--accent)]">Package details</summary>
                <pre className="mt-2 max-h-64 overflow-auto whitespace-pre-wrap break-all rounded-md bg-[var(--code-bg)] p-3 text-control">{JSON.stringify(preview, null, 2)}</pre>
              </details>
              {Array.isArray(preview.unsupported) && preview.unsupported.length > 0 && (
                <ul className="list-inside list-disc text-control text-[var(--warning)]">
                  {preview.unsupported.map((item, i) => <li key={i}>{text(item)}</li>)}
                </ul>
              )}
              <Button
                disabled={action.busy || preview.installable !== true}
                onClick={() => void action.run(async () => {
                  await post("/api/plugins/install", { preview_id: preview.preview_id, approved_summary: preview });
                  setPreview(null);
                  setName("");
                  await Promise.all([resource.refresh(), onHooksChanged()]);
                }, "Plugin installed. Refresh skills and agents to see its components.")}
              >
                Install reviewed package
              </Button>
            </div>
          )}
        </>
      }
    >
      <ul className="divide-y divide-[var(--border)]">
        {filtered.map((plugin) => (
          <li key={text(plugin.name)} className="flex items-center justify-between gap-4 py-3">
            <div className="min-w-0">
              <p className="break-words text-sm font-medium">{text(plugin.name)}</p>
              <p title={text(plugin.description)} className="mt-1 truncate text-control text-[var(--text-secondary)]">{text(plugin.description) || text(plugin.status, "Installed")}</p>
              {rows(plugin.hooks).length > 0 && (
                <p className="mt-1 text-control text-[var(--text-secondary)]">Plugin hooks {plugin.hooks_enabled === true ? "enabled" : "disabled"}</p>
              )}
            </div>
            {rows(plugin.hooks).length > 0 && (
              <Toggle
                label={`Enable hooks for ${text(plugin.name)}`}
                checked={plugin.hooks_enabled === true}
                disabled={action.busy || resource.loading || plugin.status !== "installed"}
                onChange={() => void action.run(async () => {
                  await post("/api/plugins/hooks", { name: plugin.name, enabled: plugin.hooks_enabled !== true });
                  await Promise.all([resource.refresh(), onHooksChanged()]);
                }, "Plugin hooks updated.")}
              />
            )}
          </li>
        ))}
      </ul>
    </ResourceSection>
  );
}

type PersonaDraft = { id: string; name: string; prompt: string };

function PersonaForm({ value, onChange, showId, busy, submitLabel, busyLabel, className = "space-y-3", onSubmit }: {
  value: PersonaDraft; onChange: (patch: Partial<PersonaDraft>) => void; showId?: boolean;
  busy: boolean; submitLabel: string; busyLabel: string; className?: string; onSubmit: () => void;
}) {
  return (
    <form className={className} onSubmit={(e) => { e.preventDefault(); onSubmit(); }}>
      {showId && (
        <Field label="Persona ID">
          <input className={inputClass} value={value.id} onChange={(e) => onChange({ id: e.target.value })} required pattern="[a-zA-Z0-9_-]+" maxLength={80} placeholder="researcher" disabled={busy} />
        </Field>
      )}
      <Field label="Display name">
        <input className={inputClass} value={value.name} onChange={(e) => onChange({ name: e.target.value })} required maxLength={120} disabled={busy} />
      </Field>
      <Field label="System instructions">
        <textarea className={`${inputClass} min-h-32 resize-y`} value={value.prompt} onChange={(e) => onChange({ prompt: e.target.value })} required maxLength={60000} disabled={busy} />
      </Field>
      <Button type="submit" disabled={busy}>{busy ? busyLabel : submitLabel}</Button>
    </form>
  );
}

async function loadAgents() {
  const result = await api.getAgents();
  useAppStore.setState({ agents: result.agents });
  return result;
}

function Agents({ query, resource }: { query: string; resource: Resource<Awaited<ReturnType<typeof loadAgents>>> }) {
  const action = useAction();
  const selected = useAppStore((s) => s.selectedPersonaId);
  const selectPersona = useAppStore((s) => s.setSelectedPersona);
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<PersonaDraft | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [draft, setDraft] = useState<PersonaDraft>({ id: "", name: "", prompt: "" });
  const filtered = resource.data?.agents.filter((agent) => matches(agent, query));
  if (query && !resource.loading && !resource.error && !filtered?.length) return null;

  return (
    <ResourceSection
      title="Personas & agents" aria-label="Personas & agents"
      description="Choose a persona for your next thread, or create and manage specialists with custom instructions."
      resource={resource}
      action={action}
      empty={resource.data?.agents.length === 0 ? "No personas available. Create a specialist below." : undefined}
      footer={
        <>
          <Button disabled={action.busy} aria-expanded={creating} onClick={() => setCreating(!creating)}>
            {creating ? "Cancel" : "Create persona"}
          </Button>
          {creating && (
            <PersonaForm
              showId
              value={draft}
              onChange={(p) => setDraft((d) => ({ ...d, ...p }))}
              busy={action.busy}
              submitLabel="Create persona"
              busyLabel="Creating…"
              onSubmit={() => void action.run(async () => {
                await post("/api/agents", { id: draft.id.trim(), name: draft.name.trim(), system_prompt: draft.prompt.trim() });
                setCreating(false);
                setDraft({ id: "", name: "", prompt: "" });
                await resource.refresh();
              }, "Persona created.")}
            />
          )}
        </>
      }
    >
      <ul className="divide-y divide-[var(--border)]">
        {filtered?.map((agent) => {
          const isEditing = editing?.id === agent.id;
          return (
            <li key={agent.id} className="space-y-2.5 py-3">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="min-w-0 flex-1">
                  <p className="break-words text-sm font-medium">
                    {agent.name}
                    {agent.builtin && <span className="ml-2 text-control text-[var(--text-muted)]">Built-in</span>}
                  </p>
                  {agent.description && <p title={agent.description} className="mt-1 truncate text-control text-[var(--text-secondary)]">{agent.description}</p>}
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <Button disabled={selected === agent.id} onClick={() => selectPersona(agent.id)}>
                    {selected === agent.id ? "Selected" : "Use for next thread"}
                  </Button>
                  {!agent.builtin && (
                    <>
                      <Button disabled={action.busy} onClick={() => setEditing(isEditing ? null : { id: agent.id, name: agent.name || agent.id, prompt: agent.system_prompt || "" })}>
                        {isEditing ? "Cancel" : "Edit"}
                      </Button>
                      <ConfirmButton
                        active={confirmDelete === agent.id}
                        disabled={action.busy}
                        label="Delete"
                        confirmLabel="Confirm delete"
                        onStart={() => setConfirmDelete(agent.id)}
                        onCancel={() => setConfirmDelete(null)}
                        onConfirm={() => void action.run(async () => {
                          await send("DELETE", `/api/agents/${encodeURIComponent(agent.id)}`);
                          setConfirmDelete(null);
                          if (selected === agent.id) selectPersona("main");
                          await resource.refresh();
                        }, `Deleted persona ${agent.name}.`)}
                      />
                    </>
                  )}
                </div>
              </div>
              {isEditing && editing && (
                <PersonaForm
                  className="space-y-3 rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)] p-3.5"
                  value={editing}
                  onChange={(p) => setEditing((prev) => (prev ? { ...prev, ...p } : null))}
                  busy={action.busy}
                  submitLabel="Save changes"
                  busyLabel="Saving…"
                  onSubmit={() => void action.run(async () => {
                    await send("PUT", `/api/agents/${encodeURIComponent(editing.id)}`, {
                      id: editing.id, name: editing.name.trim(), system_prompt: editing.prompt.trim(),
                    });
                    setEditing(null);
                    await resource.refresh();
                  }, `Updated persona ${editing.name}.`)}
                />
              )}
            </li>
          );
        })}
      </ul>
    </ResourceSection>
  );
}

export function ExtensionsTab() {
  const [filter, setFilter] = useState("");
  const query = filter.trim().toLowerCase();
  const skills = useResource(api.getSkills);
  const plugins = useResource(api.getPlugins);
  const catalog = useResource(api.getPluginCatalog);
  const agents = useResource(loadAgents);
  const hooks = useResource(api.getHooks);
  const entries = rows(hooks.data?.hooks).filter((hook) =>
    `${text(hook.event)} ${text(hook.action)} ${text(hook.matcher)} ${text(hook.plugin)}`.toLowerCase().includes(query));
  const noMatches = query && [skills, plugins, catalog, agents, hooks].every((resource) => !resource.loading && !resource.error)
    && !entries.length && ![
      ...rows(skills.data?.skills), ...rows(plugins.data?.plugins),
      ...rows(catalog.data?.plugins ?? catalog.data?.items), ...(agents.data?.agents ?? []),
    ].some((item) => matches(item, query));
  return (
    <div className="space-y-7">
      <input type="search" aria-label="Filter extensions" placeholder="Filter skills, plugins, and agents" value={filter} onChange={(e) => setFilter(e.target.value)} className={inputClass} />
      {noMatches && <p className="text-sm text-[var(--text-muted)]">No extensions match “{filter.trim()}”</p>}
      <Skills query={query} resource={skills} />
      <Plugins query={query} resource={plugins} catalog={catalog} onHooksChanged={hooks.refresh} />
      {(!query || hooks.loading || hooks.error || entries.length > 0) && <ResourceSection
        title="Hooks" aria-label="Hooks"
        description="Active hooks run at lifecycle events. Toggle plugin hooks above; configure local hooks in .kageha/hooks.json on the host."
        resource={hooks}
        empty={!entries.length ? "No active hooks. Enable hooks from an installed plugin or configure a local hook file." : undefined}
      >
        <ul className="divide-y divide-[var(--border)]">
          {entries.map((hook, index) => (
            <li key={`${text(hook.event)}-${index}`} className="py-3">
              <p className="text-sm font-medium">{text(hook.event)}</p>
              <p className="mt-1 break-words text-control text-[var(--text-secondary)]">
                {text(hook.action)}
                {text(hook.matcher) ? ` · ${text(hook.matcher)}` : ""}
                {text(hook.plugin) ? ` · ${text(hook.plugin)}` : " · Local hook"}
              </p>
            </li>
          ))}
        </ul>
      </ResourceSection>}
      <Agents query={query} resource={agents} />
    </div>
  );
}

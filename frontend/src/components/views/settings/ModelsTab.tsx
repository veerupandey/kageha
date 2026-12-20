import { useMemo, useState } from "react";
import type { ComponentProps } from "react";
import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Loader2,
  Play,
  Plus,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import { api } from "../../../lib/api";
import {
  canonicalProviderId,
  formatContextWindow,
  formatHealthBadge,
  groupModelsByProviderAndAccount,
  modelShortLabel,
} from "../../../lib/modelGroups";
import type { ModelEntry, ModelHealth, ModelTestResult, NamedConnection } from "../../../lib/types";
import { useAppStore } from "../../../store/appStore";
import { ModelPicker } from "../../shared/ModelPicker";
import { Button, Empty, Field, Notice, RefreshButton, ResourceState, Section, Status } from "./shared";
import { type Row, inputClass, object, post, rows, text, useAction, useResource } from "./settingsState";

async function loadModels() {
  const catalog = await api.getModels();
  useAppStore.setState({ models: catalog });
  return catalog;
}

function healthFromTestResult(res: ModelTestResult): ModelHealth {
  return {
    status: res.ok ? "ok" : res.status || "unavailable",
    http_status: res.http_status ?? (res.ok ? 200 : null),
    latency_ms: res.latency_ms ?? null,
    detail: res.error || res.raw_detail || null,
    checked_at: Date.now() / 1000,
  };
}

function classifyClientError(err: unknown): { status: string; httpStatus: number | null; detail: string } {
  const msg = err instanceof Error ? err.message : String(err);
  const httpStatus = Number(msg.match(/\b([45]\d{2})\b/)?.[1]) || null;
  const status = httpStatus === 401 || httpStatus === 403 || /authenticate|credentials/i.test(msg) ? "auth_error"
    : httpStatus === 402 || /balance|billing/i.test(msg) ? "billing_error" : httpStatus === 429 || /rate limit|quota/i.test(msg) ? "rate_limited"
    : httpStatus && httpStatus < 500 ? "config_error" : /timeout|timed out/i.test(msg) ? "timeout" : "unavailable";
  return { status, httpStatus, detail: msg };
}

function healthFeedback(health?: ModelHealth | null) {
  const code = health?.http_status || Number(health?.detail?.match(/\b([45]\d{2})\b/)?.[1]);
  if (code === 400) return "The provider rejected this request. Check the model ID and endpoint configuration.";
  if (code === 401) return "The provider could not authenticate this account. Update its API key or sign in again.";
  if (code === 403) return "This account cannot access the model. Check its model permissions with the provider.";
  if (code === 429) return "The provider is limiting requests. Wait before testing again, or check the account quota.";
  if (code >= 500) return "The provider is temporarily unavailable. Retry after its service recovers.";
  return health?.detail || "Test this model or update its connection.";
}

const availableModel = (model: ModelEntry) => model.ready !== false && model.supported !== false;
const readyModel = (model: ModelEntry) => model.ready === true && model.supported !== false;
const badgeToneClass = (tone: "ok" | "warn" | "error") =>
  tone === "ok" ? "bg-[var(--success-soft)] text-[var(--success)]"
    : tone === "warn" ? "bg-[var(--warning-soft)] text-[var(--warning)]" : "bg-[var(--danger-soft)] text-[var(--danger)]";

function ModelInput({ label, onValue, ...props }: Omit<ComponentProps<"input">, "onChange"> & {
  label?: string; onValue: (value: string) => void;
}) {
  const input = <input className={inputClass} {...props} onChange={(e) => onValue(e.target.value)} />;
  return label ? <Field label={label}>{input}</Field> : input;
}

function ModelRow({ entry, result, testing, isDefault, showDebug, busy, onDebug, onTest, onDefault }: {
  entry: ModelEntry; result?: ModelTestResult; testing: boolean; isDefault: boolean; showDebug: boolean; busy: boolean;
  onDebug: () => void; onTest: () => void; onDefault: () => void;
}) {
  const badge = formatHealthBadge(entry.health);
  const contextLabel = formatContextWindow(entry.context_window);
  return <li className="px-3 py-2">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-1.5">
          <span title={entry.id} className="truncate text-control font-medium text-[var(--text)]">{modelShortLabel(entry)}</span>
          {contextLabel && <span className="rounded bg-[var(--bg-subtle)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">{contextLabel}</span>}
          {isDefault && <span className="rounded bg-[var(--accent-soft)] px-1.5 py-0.5 text-meta font-medium text-[var(--accent)]">Default</span>}
        </div>
      </div>
      <div className="flex shrink-0 items-center gap-1.5">
        {badge ? (
          <button type="button" title={badge.tone === "ok" ? badge.detail : healthFeedback(entry.health)} onClick={onDebug}
            className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-meta font-medium ${badgeToneClass(badge.tone)}`}>
            {badge.tone === "ok" ? <CheckCircle2 size={11} /> : <AlertCircle size={11} />}{badge.label}
          </button>
        ) : (
          <Status ready={readyModel(entry)} label={entry.supported === false ? "Unsupported" : entry.ready === true ? "Ready" : "Setup required"} />
        )}
        <button type="button" disabled={testing || !readyModel(entry)} onClick={onTest} aria-label={`Test ${modelShortLabel(entry)}`}
          className="rounded-md border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-meta text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-40">
          {testing ? "Testing…" : "Test"}
        </button>
        {!isDefault && readyModel(entry) && <button type="button" disabled={busy} onClick={onDefault}
          className="rounded-md px-1.5 py-0.5 text-meta text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">Set default</button>}
      </div>
    </div>
    {badge && badge.tone !== "ok" && <p className="mt-1 text-meta text-[var(--text-secondary)]">{healthFeedback(entry.health)}</p>}
    {showDebug && (badge || result) && <div className="mt-2 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] p-2.5 text-meta">
      <p className="text-[var(--text-secondary)]">
        {entry.id} · {result?.status ?? entry.health?.status}
        {entry.health?.checked_at ? ` · Checked ${new Date(entry.health.checked_at * 1000).toLocaleString()}` : ""}
      </p>
      {(result?.error || result?.raw_detail || entry.health?.detail) && <pre className="mt-1.5 whitespace-pre-wrap break-words rounded bg-[var(--bg)] p-2 font-mono text-meta text-[var(--text-secondary)]">
        {result?.raw_detail || result?.error || entry.health?.detail}
      </pre>}
    </div>}
  </li>;
}

function ConnectionRow({ connection, codex, busy, onLogin, onRefresh, onDelete }: {
  connection: NamedConnection; codex: boolean; busy: boolean;
  onLogin: () => void; onRefresh: () => void; onDelete: () => void;
}) {
  return <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1.5 text-control">
    <div className="flex items-center gap-2">
      <span className="font-medium text-[var(--text)]">{connection.label}</span><Status ready={connection.ready === true} />
    </div>
    <div className="flex items-center gap-1">
      {codex && <>
        <button type="button" disabled={busy} onClick={onLogin}
          className="rounded px-2 py-0.5 text-meta text-[var(--accent)] hover:bg-[var(--accent-soft)]">Sign in</button>
        <button type="button" disabled={busy} onClick={onRefresh} title="Refresh models" aria-label="Refresh models"
          className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"><RefreshCw size={12} /></button>
      </>}
      <button type="button" disabled={busy} aria-label={`Remove ${connection.label}`} onClick={onDelete}
        className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--danger-soft)] hover:text-[var(--danger)]"><Trash2 size={12} /></button>
    </div>
  </div>;
}

const EFFORT_TIERS = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"] as const;

function ProviderConnectionForm({ providerId, connections, action, refresh }: { providerId?: string; connections: Row[]; action: ReturnType<typeof useAction>; refresh: () => Promise<void> }) {
  const [provider, setProvider] = useState(providerId ?? "");
  const [key, setKey] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [contextWindow, setContextWindow] = useState("");
  const [protocol, setProtocol] = useState("openai_compat");
  const [vision, setVision] = useState(false);
  const [efforts, setEfforts] = useState<string[]>([]);
  const [discovered, setDiscovered] = useState<string[]>([]);
  const [connectionForm, setConnectionForm] = useState(false);
  const listId = `discovered-models-${providerId || "new"}`;

  const toggleEffort = (tier: string) => setEfforts((prev) =>
    prev.includes(tier) ? prev.filter((t) => t !== tier) : EFFORT_TIERS.filter((t) => t === tier || prev.includes(t)));

  const discover = () => void action.run(async () => {
    const res = await post("/api/provider-setup/discover", {
      base_url: baseUrl.trim(), protocol, ...(key.trim() ? { api_key: key.trim() } : {}),
    });
    const ids = rows(res.models).map((m) => text(m.id)).filter(Boolean);
    setDiscovered(ids);
    if (!model.trim() && ids.length) setModel(ids[0]);
    if (!ids.length) throw new Error("No models returned by /models.");
  }, "Models discovered.");

  return <form className="space-y-3 pt-3"
    onSubmit={(e) => {
      e.preventDefault();
      void action.run(async () => {
        if (connectionForm) {
          const ctx = contextWindow.trim() ? Number(contextWindow.trim()) : null;
          await api.saveProviderSetup("/api/provider-setup/connect", "POST", {
            provider: provider.trim(), base_url: baseUrl.trim(), model: model.trim(), protocol, vision,
            ...(displayName.trim() ? { display_name: displayName.trim() } : {}),
            ...(ctx !== null ? { context_window: ctx } : {}),
            ...(efforts.length ? { reasoning_efforts: efforts } : {}),
            ...(key.trim() ? { api_key: key.trim() } : {}),
          });
        } else {
          await api.saveProviderSetup("/api/provider-setup/key", "POST", { provider: provider.trim(), api_key: key.trim() });
        }
        setKey("");
        await refresh();
      }, connectionForm ? "Provider connection saved." : "API key saved.");
    }}>
    {!providerId && <ModelInput label="Provider ID" value={provider} onValue={setProvider} placeholder="e.g. openai" required maxLength={64} pattern="[a-zA-Z0-9_-]+" list="settings-provider-ids" autoComplete="off" disabled={action.busy} />}
    {!providerId && <datalist id="settings-provider-ids">{connections.map((c) => <option key={text(c.id)} value={text(c.id)} />)}</datalist>}
    <ModelInput label={`API key${connectionForm ? " (optional for local endpoints)" : ""}`} type="password" autoComplete="new-password" value={key} required={!connectionForm} onValue={setKey} disabled={action.busy} maxLength={16384} />
    <label className="flex items-center gap-2 text-sm text-[var(--text-secondary)]">
      <input type="checkbox" checked={connectionForm} onChange={(e) => setConnectionForm(e.target.checked)} disabled={action.busy} className="accent-[var(--accent)]" />
      Add a model endpoint
    </label>
    {connectionForm && <div className="grid gap-3 rounded-md bg-[var(--bg-subtle)] p-3">
      <Field label="Base URL">
        <div className="flex gap-2">
          <input className={inputClass} type="url" value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} required placeholder="https://api.example.com/v1" disabled={action.busy} />
          <Button type="button" disabled={action.busy || !baseUrl.trim()} onClick={discover}>Discover</Button>
        </div>
      </Field>
      <ModelInput label="Model ID" value={model} onValue={setModel} required maxLength={255} list={listId} placeholder="e.g. my-model-1" disabled={action.busy} />
      <datalist id={listId}>{discovered.map((id) => <option key={id} value={id} />)}</datalist>
      <div className="grid gap-3 sm:grid-cols-2">
        <ModelInput label="Display name (optional)" value={displayName} onValue={setDisplayName} maxLength={128} disabled={action.busy} />
        <ModelInput label="Context window (optional)" type="number" min={1024} max={10000000} value={contextWindow} onValue={setContextWindow} placeholder="e.g. 1048576" disabled={action.busy} />
      </div>
      <Field label="Protocol">
        <select className={inputClass} value={protocol} onChange={(e) => setProtocol(e.target.value)} disabled={action.busy}>
          <option value="openai_compat">OpenAI compatible</option>
          <option value="openai_responses">OpenAI Responses</option>
          <option value="anthropic_compat">Anthropic compatible</option>
        </select>
      </Field>
      <label className="flex items-center gap-2 text-sm text-[var(--text-secondary)]">
        <input type="checkbox" checked={vision} onChange={(e) => setVision(e.target.checked)} disabled={action.busy} className="accent-[var(--accent)]" />
        Supports image input (vision)
      </label>
      <div role="group" aria-label="Reasoning effort tiers (optional)" className="grid gap-1.5 text-sm text-[var(--text-secondary)]">
        <span>Reasoning effort tiers (optional)</span>
        <div className="flex flex-wrap gap-1.5">
          {EFFORT_TIERS.map((tier) => (
            <button key={tier} type="button" aria-pressed={efforts.includes(tier)} disabled={action.busy} onClick={() => toggleEffort(tier)}
              className={`rounded-md border px-2 py-0.5 text-meta font-medium ${efforts.includes(tier) ? "border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--accent)]" : "border-[var(--border)] bg-[var(--surface)] text-[var(--text-secondary)] hover:text-[var(--text)]"}`}>
              {tier}
            </button>
          ))}
        </div>
      </div>
    </div>}
    <div className="flex flex-wrap items-center gap-2">
      <Button type="submit" disabled={action.busy}>{action.busy ? "Saving…" : connectionForm ? "Save connection" : "Save API key"}</Button>
      {action.error && <span role="alert" className="text-xs text-[var(--danger)]">{action.error}</span>}
    </div>
  </form>;
}

export function ModelsTab() {
  const modelResource = useResource(loadModels);
  const setupResource = useResource(api.getProviderSetup);
  const resource = { loading: modelResource.loading || setupResource.loading, refresh: async () => { await Promise.all([modelResource.refresh(), setupResource.refresh()]); } };
  const action = useAction();
  const runAndRefresh = (mutate: () => Promise<unknown>, success: string) => action.run(async () => {
    await mutate();
    await resource.refresh();
  }, success);
  const cached = useAppStore((s) => s.models);
  const catalog = modelResource.data ?? cached;
  const setup = setupResource.data;

  const [search, setSearch] = useState("");
  const [readyOnly, setReadyOnly] = useState(false);
  const [expandedProviders, setExpandedProviders] = useState<Record<string, boolean>>({});
  const [testingIds, setTestingIds] = useState<Record<string, boolean>>({});
  const [batchProgress, setBatchProgress] = useState<string | null>(null);
  const [testResults, setTestResults] = useState<Record<string, ModelTestResult>>({});
  const [debugModelId, setDebugModelId] = useState<string | null>(null);

  // Per-provider "+ Add account" state
  const [addingAccountFor, setAddingAccountFor] = useState<string | null>(null);
  const [accountLabel, setAccountLabel] = useState("");
  const [accountApiKey, setAccountApiKey] = useState("");
  const [codexAuthUrl, setCodexAuthUrl] = useState<{ id: string; url: string } | null>(null);

  const connections = rows(setup?.connections);
  const namedConnections = useMemo(
    () => rows(setup?.named_connections) as unknown as NamedConnection[],
    [setup?.named_connections],
  );
  const entries: ModelEntry[] = useMemo(() => {
    const base = catalog.all.length
      ? catalog.all
      : catalog.models.map((id) => ({ id, ready: true }));
    return base.map((entry) => {
      const live = testResults[entry.id];
      return live ? { ...entry, health: healthFromTestResult(live) } : entry;
    });
  }, [catalog.all, catalog.models, testResults]);

  const defaultModel = catalog.default || catalog.default_model || "";
  const locked = catalog.credentials_locked || object(setup?.credentials).locked === true;

  const imageGen = object(setup?.image_generation);
  const selectedImageProvider = text(imageGen.selected) || "auto";
  const imageOptions = rows(imageGen.options);

  const allGroups = useMemo(
    () => groupModelsByProviderAndAccount(entries, defaultModel),
    [entries, defaultModel],
  );

  const otherConnections = connections.filter((connection) => !allGroups.some((pg) => pg.providerId === text(connection.id)));
  const rowCount = allGroups.length + otherConnections.length;
  const readyProviderCount = allGroups.filter((pg) => pg.readyCount > 0).length;
  const visibleGroups = useMemo(() => {
    const q = search.trim().toLowerCase();
    return allGroups
      .map((pg) => {
        const accounts = pg.accounts
          .map((acc) => ({
            ...acc,
            models: acc.models.filter((m) =>
              (!readyOnly || readyModel(m)) &&
              (!q || [m.id, modelShortLabel(m), pg.label, pg.providerId, acc.label]
                .some((label) => label.toLowerCase().includes(q))),
            ),
          }))
          .filter((acc) => acc.models.length > 0);
        const totalCount = accounts.reduce((s, a) => s + a.models.length, 0);
        const readyCount = accounts.reduce(
          (s, a) => s + a.models.filter(availableModel).length,
          0,
        );
        return { ...pg, accounts, totalCount, readyCount };
      })
      .filter((pg) => pg.totalCount > 0);
  }, [allGroups, readyOnly, search]);

  async function saveDefault(id: string) {
    await post("/api/provider-setup/roles", { default: id });
    const models = await api.getModels();
    useAppStore.setState((s) => ({
      models,
      selectedModel:
        s.activeSessionId && s.detailsById[s.activeSessionId]?.model_override
          ? s.selectedModel
          : models.default || models.default_model || null,
    }));
    await resource.refresh();
  }

  async function runSingleTest(entry: ModelEntry): Promise<ModelTestResult> {
    setTestingIds((prev) => ({ ...prev, [entry.id]: true }));
    const started = performance.now();
    try {
      const res = await api.testModel(entry.id, { detailed: true }).catch((err): ModelTestResult => {
        const classified = classifyClientError(err);
        return {
          ok: false, model_id: entry.id, status: classified.status, http_status: classified.httpStatus,
          latency_ms: Math.round(performance.now() - started), error: classified.detail, raw_detail: classified.detail,
        };
      });
      const normalized: ModelTestResult = {
        ...res,
        ok: res.ok !== false,
        model_id: res.model_id || entry.id,
        provider: res.provider || entry.provider,
        protocol: res.protocol || entry.protocol,
        connection_id: res.connection_id ?? entry.connection_id ?? null,
        connection_label: res.connection_label ?? entry.connection_label ?? null,
        display_name: res.display_name || modelShortLabel(entry),
        status: res.ok !== false ? "ok" : res.status || "unavailable",
        latency_ms: res.latency_ms ?? Math.round(performance.now() - started),
      };
      setTestResults((prev) => ({ ...prev, [entry.id]: normalized }));
      if (!normalized.ok) setDebugModelId(entry.id);
      return normalized;
    } finally {
      setTestingIds((prev) => ({ ...prev, [entry.id]: false }));
    }
  }

  async function runBatchTest(targets: ModelEntry[]) {
    if (targets.length === 0) return;
    setExpandedProviders((prev) => ({ ...prev, ...Object.fromEntries(targets.map((m) => [canonicalProviderId(m.provider), true])) }));
    setBatchProgress(`Testing 0/${targets.length}…`);
    try {
      // Prefer backend parallel batch endpoint when available; fall back seamlessly to
      // bounded client-side probes so diagnostics work against any backend version.
      const res = await api.testProviders(targets.map((t) => t.id));
      const results = res.results ?? [];
      setTestResults((prev) => ({ ...prev, ...Object.fromEntries(results.map((item) => [item.model_id, item])) }));
      const passCount = results.filter((r) => r.ok).length;
      const failCount = results.length - passCount;
      setBatchProgress(null);
      await resource.refresh();
      useAppStore.getState().pushToast({
        title: `Provider test complete: ${passCount} passed, ${failCount} failed`,
        tone: failCount > 0 ? "warning" : "success",
      });
      if (failCount > 0) {
        const firstFail = results.find((r) => !r.ok);
        if (firstFail) setDebugModelId(firstFail.model_id);
      }
    } catch {
      // Fallback: probe 3 at a time via /api/provider-setup/test
      let completed = 0;
      for (let i = 0; i < targets.length; i += 3) {
        const batch = targets.slice(i, i + 3);
        await Promise.all(
          batch.map(async (entry) => {
            await runSingleTest(entry);
            completed += 1;
            setBatchProgress(`Testing ${completed}/${targets.length}…`);
          }),
        );
      }
      setBatchProgress(null);
    }
  }

  const representativeReadyTargets = useMemo(() => {
    const picked: ModelEntry[] = [];
    for (const pg of allGroups) {
      for (const acc of pg.accounts) {
        const firstReady = acc.models.find(availableModel);
        if (firstReady) picked.push(firstReady);
      }
    }
    return picked;
  }, [allGroups]);


  return <div className="space-y-7">
    <div className="sticky top-0 z-10 bg-[var(--bg)] pb-2">
      {/* Default Model Selector (grouped by Provider · Account) */}
      <Section
        title="Default model"
        description="Used for new threads and threads without a model override."
        action={<RefreshButton loading={resource.loading || action.busy} refresh={resource.refresh} />}
      >
        <ResourceState {...modelResource} label="Loading models…" />
        <Field label="Model">
          <ModelPicker
            variant="field"
            side="bottom"
            triggerAriaLabel="Model"
            includeUnavailable
            models={entries}
            value={defaultModel || null}
            defaultModelId={defaultModel}
            disabled={action.busy || modelResource.loading || Boolean(modelResource.error)}
            onSelect={(id) => {
              if (id) {
                void action.run(() => saveDefault(id), "Default model saved. Applies to new runs.");
              }
            }}
          />
        </Field>
      </Section>
    </div>
    <Notice {...action} />

    {locked && <div className="space-y-3 rounded-xl border border-[var(--warning)] bg-[var(--warning-soft)] p-4">
      <div>
        <h3 className="text-sm font-semibold">Credentials are locked</h3>
        <p className="mt-1 text-sm text-[var(--text-secondary)]">
          Unlock the host’s Keychain to use saved provider credentials. A system prompt may appear on the host.
        </p>
      </div>
      <Button disabled={action.busy} onClick={() => void runAndRefresh(() => post("/api/provider-setup/unlock"), "Keychain unlock requested. Credential status refreshed.")}>
        Unlock Keychain
      </Button>
    </div>}

    {imageOptions.length > 0 && (
      <Section
        title="Image model"
        description="Choose how images are generated and edited. Auto matches the active thread's provider (Codex, Gemini, or OpenAI) and falls back to Gemini or any ready provider."
      >
        <div role="radiogroup" aria-label="Image model provider" className="grid gap-2 sm:grid-cols-2">
          {imageOptions.map((option) => {
            const id = text(option.id);
            const label = text(option.label) || id;
            const description = text(option.description);
            const selected = selectedImageProvider === id;
            const modelChoices = rows(option.models);
            const selectedProviderModel = text(option.model) || text(object(imageGen.models)[id]);
            const saveImage = (body: Record<string, unknown>) =>
              void runAndRefresh(() => post("/api/provider-setup/image-generation", body), "Image model saved. Applies to new runs.");
            return (
              <div
                key={id}
                className={`rounded-xl border p-3 transition ${
                  selected
                    ? "border-[var(--accent)] bg-[var(--accent-soft)]/35"
                    : "border-[var(--border)] bg-[var(--bg-subtle)] hover:border-[var(--border-strong)]"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <button
                    type="button"
                    role="radio"
                    aria-checked={selected}
                    disabled={action.busy}
                    onClick={() => saveImage({ provider: id })}
                    className="min-w-0 flex-1 text-left focus-visible:outline-2 focus-visible:outline-[var(--accent)]"
                  >
                    <div className="flex items-center gap-2">
                      <span
                        aria-hidden="true"
                        className={`h-3.5 w-3.5 shrink-0 rounded-full border ${
                          selected
                            ? "border-[var(--accent)] bg-[var(--accent)] shadow-[inset_0_0_0_2.5px_var(--bg)]"
                            : "border-[var(--border-strong)] bg-transparent"
                        }`}
                      />
                      <span className="text-sm font-semibold text-[var(--text)]">{label}</span>
                    </div>
                    {description && (
                      <p className="mt-1 pl-5 text-meta leading-snug text-[var(--text-secondary)]">
                        {description}
                      </p>
                    )}
                  </button>
                  {id !== "auto" && <Status ready={option.ready === true} />}
                </div>
                {modelChoices.length > 0 && (
                  <div className="mt-2.5 pl-5">
                    <label className="sr-only" htmlFor={`image-model-${id}`}>{label} model</label>
                    <select
                      id={`image-model-${id}`}
                      aria-label={`${label} model`}
                      disabled={action.busy}
                      value={selectedProviderModel}
                      onChange={(e) => saveImage({ models: { [id]: e.target.value } })}
                      className={inputClass}
                    >
                      {modelChoices.map((choice) => {
                        const modelId = text(choice.id);
                        return (
                          <option key={modelId} value={modelId}>
                            {text(choice.label) || modelId} ({modelId})
                          </option>
                        );
                      })}
                    </select>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      </Section>
    )}

    {/* Provider & Account Hub with Live Testing + Debugging */}
    <Section
      title="Providers & accounts"
      description="Expand a provider to manage accounts and model diagnostics."
      action={
        <Button disabled={action.busy || Boolean(batchProgress) || representativeReadyTargets.length === 0} onClick={() => void runBatchTest(representativeReadyTargets)}>
          <span className="inline-flex items-center gap-1.5">
            {batchProgress ? <Loader2 size={13} className="animate-spin" /> : <Play size={13} />}
            {batchProgress || `Test all providers (${representativeReadyTargets.length})`}
          </span>
        </Button>
      }
    >
      <ResourceState {...setupResource} label="Loading provider connections…" />
      {rowCount > 0 && <div className="flex flex-wrap items-center gap-2">
        <div className="flex min-w-[200px] flex-1 items-center gap-2">
          <Search size={13} className="shrink-0 text-[var(--text-muted)]" />
          <ModelInput type="search" aria-label="Search providers and models" value={search} onValue={setSearch} placeholder="Search providers, accounts, or models" className={inputClass} />
        </div>
        <div role="group" aria-label="Filter providers" className="inline-flex shrink-0 items-center rounded-lg border border-[var(--border)] bg-[var(--bg-subtle)] p-0.5 text-xs">
          <button type="button" aria-pressed={!readyOnly} onClick={() => setReadyOnly(false)}
            className={`rounded-md px-2.5 py-1 font-medium transition ${!readyOnly ? "bg-[var(--surface)] text-[var(--text)] shadow-sm" : "text-[var(--text-muted)] hover:text-[var(--text)]"}`}>
            All ({allGroups.length})
          </button>
          <button type="button" aria-pressed={readyOnly} onClick={() => setReadyOnly(true)}
            className={`rounded-md px-2.5 py-1 font-medium transition ${readyOnly ? "bg-[var(--surface)] text-[var(--text)] shadow-sm" : "text-[var(--text-muted)] hover:text-[var(--text)]"}`}>
            Ready ({readyProviderCount})
          </button>
        </div>
      </div>}

      {codexAuthUrl && <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--accent)]/40 bg-[var(--accent-soft)] p-3 text-control">
        <span className="text-[var(--text)]">
          Complete ChatGPT sign-in for your Codex account, then click Refresh.
        </span>
        <div className="flex items-center gap-2">
          <a href={codexAuthUrl.url} target="_blank" rel="noreferrer"
            className="inline-flex items-center gap-1 rounded-md bg-[var(--accent)] px-2.5 py-1 font-medium text-white">
            Open sign-in <ExternalLink size={11} />
          </a>
          <Button onClick={() => void action.run(async () => {
            await api.codexConnectionRefresh(codexAuthUrl.id);
            setCodexAuthUrl(null);
            await resource.refresh();
          }, "Codex account refreshed.")}>
            Refresh
          </Button>
        </div>
      </div>}

      <div className="space-y-2.5">
        {visibleGroups.map((pg) => {
          const explicit = expandedProviders[pg.providerId];
          const expanded = explicit !== undefined ? explicit : Boolean(search.trim());
          const providerNamedConns = namedConnections.filter(
            (c) => canonicalProviderId(c.provider) === pg.providerId,
          );
          const isCodex = pg.providerId === "openai-codex-app";
          const providerHealthBadges = pg.accounts
            .flatMap((a) => a.models)
            .map((m) => formatHealthBadge(m.health))
            .filter((b): b is NonNullable<typeof b> => Boolean(b));
          const worstBadge =
            providerHealthBadges.find((b) => b.tone === "error") ||
            providerHealthBadges.find((b) => b.tone === "warn") ||
            providerHealthBadges.find((b) => b.tone === "ok") ||
            null;
          const providerTargets = pg.accounts
            .map((a) => a.models.find(availableModel))
            .filter((m): m is ModelEntry => Boolean(m));

          return <div key={pg.providerId} className="overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--bg-subtle)]">
            <button type="button" aria-expanded={expanded}
              onClick={() => setExpandedProviders((prev) => ({ ...prev, [pg.providerId]: !expanded }))}
              className="flex w-full items-center gap-2 px-3.5 py-3 text-left">
              {expanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
              <span aria-label={worstBadge?.label ?? (pg.readyCount ? "Ready" : "Setup required")} className={`h-2 w-2 shrink-0 rounded-full ${worstBadge?.tone === "error" ? "bg-[var(--danger)]" : worstBadge?.tone === "warn" ? "bg-[var(--warning)]" : pg.readyCount ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />
              <span className="min-w-0 flex-1">
                <span className="block text-sm font-semibold">{pg.label}</span>
                <span className="block truncate text-meta text-[var(--text-secondary)]">{pg.readyCount}/{pg.totalCount} ready{pg.accounts.length > 1 ? ` · ${pg.accounts.length} accounts` : ""}{!expanded && worstBadge && <> · <span>{worstBadge.label}</span></>}</span>
              </span>
            </button>
            {expanded && <div className="space-y-3 border-t border-[var(--border)] bg-[var(--bg)] p-3">
              <div className="flex gap-2">
                <Button disabled={action.busy || Boolean(batchProgress) || !providerTargets.length} onClick={() => void runBatchTest(providerTargets)}>Test provider</Button>
                <Button disabled={action.busy} onClick={() => setAddingAccountFor(addingAccountFor === pg.providerId ? null : pg.providerId)}><Plus size={11} /> Account</Button>
              </div>
              <details>
                <summary className="cursor-pointer text-control text-[var(--text-secondary)]">Credentials & endpoint</summary>
                <ProviderConnectionForm providerId={pg.providerId} connections={connections} action={action} refresh={resource.refresh} />
              </details>
              {/* Add Account Form */}
              {addingAccountFor === pg.providerId && <form className="space-y-2.5 rounded-md border border-[var(--border-strong)] bg-[var(--bg-subtle)] p-3"
                onSubmit={(e) => {
                  e.preventDefault();
                  void action.run(async () => {
                    const created = await api.createConnection({
                      provider: pg.providerId,
                      label: accountLabel.trim() || undefined,
                      ...(isCodex ? {} : { api_key: accountApiKey.trim() }),
                    });
                    setAddingAccountFor(null);
                    setAccountLabel("");
                    setAccountApiKey("");
                    if (isCodex && created.id) {
                      const login = await api.codexConnectionLogin(created.id).catch(() => null);
                      if (login?.authorization_url) {
                        setCodexAuthUrl({ id: created.id, url: login.authorization_url });
                      }
                    }
                    await resource.refresh();
                  }, isCodex ? "Codex account created. Complete sign-in to load its models." : `${pg.label} account added.`);
                }}>
                <div className="text-control font-medium text-[var(--text)]">
                  Add {pg.label} account
                </div>
                <div className="grid gap-2 sm:grid-cols-2">
                  <ModelInput aria-label="Account label" value={accountLabel} onValue={setAccountLabel} placeholder={isCodex ? "e.g. Personal, Work, Team" : "e.g. Work account"} maxLength={80} className={inputClass} disabled={action.busy} />
                  {!isCodex && <ModelInput aria-label="Account API key" type="password" required value={accountApiKey} onValue={setAccountApiKey} placeholder="API key for this account" maxLength={16384} className={inputClass} disabled={action.busy} />}
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <Button type="submit" disabled={action.busy}>{action.busy ? "Saving…" : isCodex ? "Create & sign in" : "Save account"}</Button>
                  <Button type="button" onClick={() => setAddingAccountFor(null)} disabled={action.busy}>
                    Cancel
                  </Button>
                  {action.error && <span role="alert" className="text-xs text-[var(--danger)]">{action.error}</span>}
                </div>
              </form>}

              {/* Named Accounts Management Strip */}
              {providerNamedConns.length > 0 && <div className="space-y-1.5">
                <div className="text-meta font-semibold uppercase tracking-wider text-[var(--text-muted)]">
                  Connected accounts
                </div>
                {providerNamedConns.map((conn) => <ConnectionRow key={conn.id} connection={conn} codex={isCodex} busy={action.busy}
                  onLogin={() => void action.run(async () => {
                    const login = await api.codexConnectionLogin(conn.id);
                    if (login.authorization_url) setCodexAuthUrl({ id: conn.id, url: login.authorization_url });
                  }, "Codex sign-in link ready.")}
                  onRefresh={() => void runAndRefresh(() => api.codexConnectionRefresh(conn.id), `Refreshed ${conn.label}.`)}
                  onDelete={() => void runAndRefresh(() => api.deleteConnection(conn.id), `Removed ${conn.label}.`)} />)}
              </div>}

              {/* Account-Grouped Models List */}
              {pg.accounts.map((acc) => (
                <div key={acc.accountKey} className="space-y-1">
                  {pg.accounts.length > 1 && <div className="px-1 pt-1 text-meta font-semibold uppercase tracking-wider text-[var(--text-muted)]">
                    Account · <span className="text-[var(--text-secondary)]">{acc.label}</span>
                  </div>}
                  <ul className="divide-y divide-[var(--border)] rounded-md border border-[var(--border)]">
                    {acc.models.map((entry) => <ModelRow key={entry.id} entry={entry} result={testResults[entry.id]}
                      testing={Boolean(testingIds[entry.id])} isDefault={entry.id === defaultModel} showDebug={debugModelId === entry.id} busy={action.busy}
                      onDebug={() => setDebugModelId(debugModelId === entry.id ? null : entry.id)} onTest={() => void runSingleTest(entry)}
                      onDefault={() => void action.run(() => saveDefault(entry.id), "Default model saved. Applies to new runs.")} />)}
                  </ul>
                </div>
              ))}
            </div>}
          </div>;
        })}
      </div>

      {otherConnections.filter((connection) => [connection.id, connection.label, connection.name].some((value) => text(value).toLowerCase().includes(search.trim().toLowerCase()))).map((connection) => {
        const id = text(connection.id);
        const expanded = Boolean(expandedProviders[id]);
        return <div key={id} className="rounded-xl border border-[var(--border)] px-3.5 py-3">
          <button type="button" aria-expanded={expanded} className="flex w-full items-center gap-2 text-left" onClick={() => setExpandedProviders((prev) => ({ ...prev, [id]: !expanded }))}>
            {expanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
            <span aria-hidden="true" className={`h-2 w-2 rounded-full ${connection.ready === true ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />
            <span className="min-w-0"><span className="block text-sm font-medium">{text(connection.label) || text(connection.name) || id}</span><span className="block truncate text-meta text-[var(--text-secondary)]">{connection.ready === true ? "Connected" : "Setup required"} · No models</span></span>
          </button>
          {expanded && <ProviderConnectionForm providerId={id} connections={connections} action={action} refresh={resource.refresh} />}
        </div>;
      })}

      {!visibleGroups.length && !connections.length && !resource.loading && <Empty>No matching providers or models. Add a provider connection below.</Empty>}
    </Section>

    <details className="rounded-xl border border-[var(--border)] p-4">
      <summary className="cursor-pointer text-sm font-medium">Add provider connection</summary>
      <ProviderConnectionForm connections={connections} action={action} refresh={resource.refresh} />
    </details>

    <details className="rounded-xl border border-[var(--border)] p-4">
      <summary className="cursor-pointer text-sm font-medium">Codex inventory</summary>
      <div className="flex flex-wrap items-center gap-3">
        <Button disabled={action.busy || resource.loading} onClick={() => void runAndRefresh(() => post("/api/provider-setup/codex/refresh"), "Codex inventory refreshed.")}>
          Refresh Codex
        </Button>
        {text(object(setup?.codex).state) && <span className="text-sm text-[var(--text-secondary)]">{text(object(setup?.codex).state)}</span>}
      </div>
    </details>
  </div>;
}

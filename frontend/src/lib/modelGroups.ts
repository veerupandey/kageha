import type { ModelEntry, ModelHealth } from "./types";

export interface AccountGroup {
  accountKey: string;
  connectionId: string | null;
  label: string;
  models: ModelEntry[];
}

export interface ProviderGroup {
  providerId: string;
  label: string;
  readyCount: number;
  totalCount: number;
  accounts: AccountGroup[];
}

const PROVIDER_LABELS: Record<string, string> = {
  "openai-codex-app": "Codex",
  openai: "OpenAI",
  anthropic: "Anthropic",
  gemini: "Gemini",
  commandcode: "Command Code",
  zai: "Z.ai",
  antigravity: "Antigravity",
  lmstudio: "LM Studio",
};

export const PROVIDER_PRIORITY = [
  "openai-codex-app",
  "openai",
  "anthropic",
  "gemini",
  "commandcode",
  "zai",
  "antigravity",
  "lmstudio",
];

const KNOWN_PREFIXES = new Set([
  ...Object.keys(PROVIDER_LABELS),
  "commandcode-messages",
]);

const TIER_WEIGHTS: Record<string, number> = {
  astra: 60,
  fable: 60,
  opus: 60,
  max: 60,
  neon: 60,
  pro: 60,
  sol: 40,
  sonnet: 40,
  argon: 40,
  carbon: 40,
  codex: 40,
  terra: 25,
  hydrogen: 25,
  flashx: 10,
  flash: 10,
  mini: 10,
  haiku: 10,
  luna: 10,
  lite: 10,
  nano: 10,
  micro: 10,
};

export function canonicalProviderId(provider?: string | null): string {
  const raw = (provider || "other").trim().toLowerCase();
  if (raw === "commandcode-messages") return "commandcode";
  return raw || "other";
}

export function providerDisplayName(providerId: string): string {
  const id = canonicalProviderId(providerId);
  if (PROVIDER_LABELS[id]) return PROVIDER_LABELS[id];
  return id
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}

function stripProviderPrefix(raw: string): string {
  const withoutConn = raw.replace(/^connection\/[a-f0-9]{32}\//i, "");
  const slash = withoutConn.indexOf("/");
  if (slash > 0) {
    const prefix = withoutConn.slice(0, slash).toLowerCase();
    if (KNOWN_PREFIXES.has(prefix)) {
      return withoutConn.slice(slash + 1);
    }
  }
  return withoutConn;
}

export function modelShortLabel(entry: ModelEntry): string {
  const explicit = entry.display_name?.trim();
  if (explicit) return explicit;
  const fallback = (entry.model || entry.id || "").trim();
  return stripProviderPrefix(fallback) || fallback;
}

export function formatContextWindow(tokens?: number | null): string | null {
  if (!tokens || tokens <= 0) return null;
  if (tokens >= 1_000_000) {
    return tokens <= 1_060_000 ? "1M" : `${Number((tokens / 1_000_000).toFixed(1))}M`;
  }
  if (tokens >= 1_000) {
    return `${Math.round(tokens / 1_000)}K`;
  }
  return `${tokens}`;
}

export function healthRank(health?: ModelHealth | null): number {
  if (!health?.status) return 0;
  if (health.status === "ok") return 0;
  if (health.status === "rate_limited" || health.status === "timeout") return 1;
  return 2;
}

function extractVersion(raw: string): [number, number, number] {
  const cleaned = raw.toLowerCase().replace(/\b\d+[bm]\b/g, " ");
  const dotted = cleaned.match(/(?:^|[\s\-_/mv])(\d{1,2})\.(\d{1,2})(?:\.(\d{1,2}))?(?=$|[\s\-_:])/);
  if (dotted) {
    return [Number(dotted[1]), Number(dotted[2]), Number(dotted[3] ?? 0)];
  }
  const hyphenated = cleaned.match(/(?:^|[\s\-_/])(\d{1,2})-(\d{1,2})(?=$|[\s\-_:])/);
  if (hyphenated) {
    return [Number(hyphenated[1]), Number(hyphenated[2]), 0];
  }
  const majorOnly = cleaned.match(/(?:^|[\s\-_/]|(?:^|[^a-z])(?:v|m))(\d{1,2})(?=$|[\s\-_:])/);
  if (majorOnly) {
    return [Number(majorOnly[1]), 0, 0];
  }
  return [0, 0, 0];
}

function parseModelVersion(entry: ModelEntry): [number, number, number] {
  const fromLabel = extractVersion(modelShortLabel(entry));
  if (fromLabel[0] > 0 || fromLabel[1] > 0 || fromLabel[2] > 0) return fromLabel;
  return extractVersion(stripProviderPrefix(entry.model || entry.id || ""));
}

function parseTierWeight(entry: ModelEntry): number {
  const tokens = `${modelShortLabel(entry)} ${entry.model ?? ""} ${entry.id}`
    .toLowerCase()
    .split(/[^a-z0-9]+/)
    .filter(Boolean);
  let best = 30;
  let found = false;
  for (const token of tokens) {
    const weight = TIER_WEIGHTS[token];
    if (weight !== undefined && (!found || weight > best)) {
      best = weight;
      found = true;
    }
  }
  return best;
}

export function compareModels(a: ModelEntry, b: ModelEntry): number {
  const availA = a.ready === true && a.supported !== false ? 2 : a.ready !== false && a.supported !== false ? 1 : 0;
  const availB = b.ready === true && b.supported !== false ? 2 : b.ready !== false && b.supported !== false ? 1 : 0;
  if (availA !== availB) return availB - availA;

  const healthDiff = healthRank(a.health) - healthRank(b.health);
  if (healthDiff !== 0) return healthDiff;

  const verA = parseModelVersion(a);
  const verB = parseModelVersion(b);
  for (let i = 0; i < 3; i += 1) {
    if (verA[i] !== verB[i]) return verB[i] - verA[i];
  }

  const tierDiff = parseTierWeight(b) - parseTierWeight(a);
  if (tierDiff !== 0) return tierDiff;

  const ctxDiff = (b.context_window ?? 0) - (a.context_window ?? 0);
  if (ctxDiff !== 0) return ctxDiff;

  return modelShortLabel(a).localeCompare(modelShortLabel(b));
}

export function formatHealthBadge(
  health?: ModelHealth | null,
): { label: string; tone: "ok" | "warn" | "error"; detail: string } | null {
  if (!health?.status) return null;
  const ms = typeof health.latency_ms === "number" ? health.latency_ms : null;
  const speed = ms !== null ? (ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${ms}ms`) : "";
  switch (health.status) {
    case "ok":
      return {
        label: speed ? `OK · ${speed}` : "OK",
        tone: "ok",
        detail: speed ? `Responded in ${speed}` : "Model responded OK",
      };
    case "rate_limited":
      return {
        label: health.http_status ? `${health.http_status} Limit` : "Rate limit",
        tone: "warn",
        detail: health.detail || "Provider rate limited",
      };
    case "billing_error":
      return {
        label: "402 Balance",
        tone: "error",
        detail: health.detail || "Prepaid balance exhausted",
      };
    case "auth_error":
      return {
        label: "Auth",
        tone: "error",
        detail: health.detail || "Authentication rejected",
      };
    case "config_error":
      return {
        label: health.http_status ? `${health.http_status} Config` : "Config",
        tone: "error",
        detail: health.detail || "Invalid model configuration or endpoint",
      };
    case "timeout":
      return {
        label: "Timeout",
        tone: "warn",
        detail: health.detail || "Request timed out",
      };
    default:
      return {
        label: "Error",
        tone: "error",
        detail: health.detail || "Provider unavailable",
      };
  }
}

export function groupModelsByProviderAndAccount(
  models: ModelEntry[],
  selectedModel?: string | null,
): ProviderGroup[] {
  const seen = new Set<string>();
  const byProvider = new Map<string, Map<string, AccountGroup>>();

  for (const m of models) {
    const providerId = canonicalProviderId(m.provider);
    const connectionId = typeof m.connection_id === "string" && m.connection_id ? m.connection_id : null;
    const accountKey = connectionId ?? "default";
    const accountLabel =
      typeof m.connection_label === "string" && m.connection_label.trim()
        ? m.connection_label.trim()
        : "Default";
    const label = modelShortLabel(m);
    const dedupeKey = `${providerId}::${accountKey}::${label.toLowerCase()}`;
    if (seen.has(dedupeKey) && m.id !== selectedModel) continue;
    seen.add(dedupeKey);

    let accounts = byProvider.get(providerId);
    if (!accounts) {
      accounts = new Map();
      byProvider.set(providerId, accounts);
    }
    let bucket = accounts.get(accountKey);
    if (!bucket) {
      bucket = { accountKey, connectionId, label: accountLabel, models: [] };
      accounts.set(accountKey, bucket);
    }
    bucket.models.push(m);
  }

  const groups: ProviderGroup[] = [];
  for (const [providerId, accountsMap] of byProvider.entries()) {
    const accounts = Array.from(accountsMap.values())
      .map((acc) => ({
        ...acc,
        models: [...acc.models].sort(compareModels),
      }))
      .sort((a, b) => {
        if (a.accountKey === "default" && b.accountKey !== "default") return -1;
        if (b.accountKey === "default" && a.accountKey !== "default") return 1;
        return a.label.localeCompare(b.label);
      });

    const totalCount = accounts.reduce((sum, a) => sum + a.models.length, 0);
    const readyCount = accounts.reduce(
      (sum, a) => sum + a.models.filter((m) => m.ready !== false && m.supported !== false).length,
      0,
    );
    groups.push({
      providerId,
      label: providerDisplayName(providerId),
      readyCount,
      totalCount,
      accounts,
    });
  }

  return groups.sort((a, b) => {
    const aHasReady = a.readyCount > 0 ? 0 : 1;
    const bHasReady = b.readyCount > 0 ? 0 : 1;
    if (aHasReady !== bHasReady) return aHasReady - bHasReady;
    const ia = PROVIDER_PRIORITY.indexOf(a.providerId);
    const ib = PROVIDER_PRIORITY.indexOf(b.providerId);
    if (ia !== -1 || ib !== -1) return (ia === -1 ? 999 : ia) - (ib === -1 ? 999 : ib);
    return a.label.localeCompare(b.label);
  });
}

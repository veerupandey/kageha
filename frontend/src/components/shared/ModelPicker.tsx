import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import * as Popover from "@radix-ui/react-popover";
import { Check, ChevronDown, Search, Sparkles } from "lucide-react";
import {
  canonicalProviderId,
  formatContextWindow,
  formatHealthBadge,
  groupModelsByProviderAndAccount,
  modelShortLabel,
  providerDisplayName,
} from "../../lib/modelGroups";
import type { ModelEntry } from "../../lib/types";

const HEALTH_TONE_CLS = {
  ok: { dot: "bg-[var(--success)]", badge: "bg-[var(--success-soft)] text-[var(--success)]" },
  warn: { dot: "bg-[var(--warning)]", badge: "bg-[var(--warning-soft)] text-[var(--warning)]" },
  error: { dot: "bg-[var(--danger)]", badge: "bg-[var(--danger-soft)] text-[var(--danger)]" },
} as const;

export interface ModelPickerProps {
  models: ModelEntry[];
  value: string | null;
  defaultModelId?: string;
  onSelect: (modelId: string | null) => void | Promise<void>;
  allowAuto?: boolean;
  includeUnavailable?: boolean;
  disabled?: boolean;
  side?: "top" | "bottom";
  align?: "start" | "end";
  variant?: "pill" | "field";
  triggerAriaLabel?: string;
  footer?: ReactNode;
}

type SelectableOption =
  | { kind: "auto"; key: "auto"; label: string }
  | { kind: "model"; key: string; model: ModelEntry; disabled: boolean };

function isModelSelectable(model: ModelEntry, strictReady: boolean): boolean {
  if (model.supported === false) return false;
  return strictReady ? model.ready === true : model.ready !== false;
}

export function ModelPicker({
  models,
  value,
  defaultModelId,
  onSelect,
  allowAuto = false,
  includeUnavailable = false,
  disabled = false,
  side = "top",
  align = "start",
  variant = "pill",
  triggerAriaLabel,
  footer,
}: ModelPickerProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [providerFilter, setProviderFilter] = useState<string>("all");
  const [activeKey, setActiveKey] = useState<string | null>(null);
  const listboxId = useId();
  const optionRefs = useRef<Record<string, HTMLButtonElement | null>>({});

  const selectedEntry = useMemo(
    () => (value ? models.find((m) => m.id === value) : undefined),
    [models, value],
  );
  const defaultEntry = useMemo(
    () => (defaultModelId ? models.find((m) => m.id === defaultModelId) : undefined),
    [models, defaultModelId],
  );
  const defaultLabel = defaultEntry ? modelShortLabel(defaultEntry) : defaultModelId?.split("/").pop() || "";

  const currentLabel = useMemo(() => {
    if (!value) return "Auto";
    if (!selectedEntry) {
      return variant === "field" ? `${value} (unavailable)` : value.split("/").pop() || value;
    }
    const base = modelShortLabel(selectedEntry);
    return variant === "pill" && selectedEntry.connection_label
      ? `${base} · ${selectedEntry.connection_label}`
      : base;
  }, [selectedEntry, value, variant]);

  const currentHealth = formatHealthBadge(selectedEntry?.health);

  const allGroups = useMemo(
    () => groupModelsByProviderAndAccount(models, value),
    [models, value],
  );

  const activeProviderFilter =
    providerFilter !== "all" && allGroups.some((g) => g.providerId === providerFilter)
      ? providerFilter
      : "all";

  const filteredGroups = useMemo(() => {
    const q = query.trim().toLowerCase();
    const scoped = activeProviderFilter === "all"
      ? allGroups
      : allGroups.filter((pg) => pg.providerId === activeProviderFilter);
    if (!q) return scoped;
    return scoped
      .map((pg) => {
        const accounts = pg.accounts
          .map((acc) => ({
            ...acc,
            models: acc.models.filter((m) =>
              [
                m.id,
                m.display_name,
                m.model,
                m.provider,
                pg.label,
                pg.providerId,
                acc.label,
                m.connection_label,
              ].some((f) => (f || "").toLowerCase().includes(q)),
            ),
          }))
          .filter((acc) => acc.models.length > 0);
        const totalCount = accounts.reduce((s, a) => s + a.models.length, 0);
        const readyCount = accounts.reduce(
          (s, a) => s + a.models.filter((m) => m.ready !== false && m.supported !== false).length,
          0,
        );
        return { ...pg, accounts, totalCount, readyCount };
      })
      .filter((pg) => pg.totalCount > 0);
  }, [allGroups, activeProviderFilter, query]);

  const flatOptions = useMemo(() => {
    const list: SelectableOption[] = [];
    if (allowAuto) {
      list.push({
        kind: "auto",
        key: "auto",
        label: defaultLabel ? `Auto · ${defaultLabel}` : "Auto",
      });
    }
    for (const pg of filteredGroups) {
      for (const acc of pg.accounts) {
        for (const model of acc.models) {
          list.push({
            kind: "model",
            key: model.id,
            model,
            disabled: !isModelSelectable(model, includeUnavailable),
          });
        }
      }
    }
    return list;
  }, [allowAuto, defaultLabel, filteredGroups, includeUnavailable]);

  const enabledOptions = useMemo(
    () => flatOptions.filter((opt) => opt.kind === "auto" || !opt.disabled),
    [flatOptions],
  );

  const resolvedActiveKey = useMemo(() => {
    if (activeKey && enabledOptions.some((o) => o.key === activeKey)) return activeKey;
    if (value && enabledOptions.some((o) => o.key === value)) return value;
    if (!value && allowAuto) return "auto";
    return enabledOptions[0]?.key ?? null;
  }, [activeKey, allowAuto, enabledOptions, value]);

  useEffect(() => {
    if (!open || !resolvedActiveKey) return;
    optionRefs.current[resolvedActiveKey]?.scrollIntoView?.({ block: "nearest" });
  }, [open, resolvedActiveKey]);

  const commitSelection = async (modelId: string | null) => {
    setOpen(false);
    await onSelect(modelId);
  };

  const handleOpenChange = (next: boolean) => {
    setOpen(next);
    if (!next) {
      setQuery("");
      setProviderFilter("all");
      setActiveKey(null);
    }
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    if (!open) {
      if (variant === "field" && (e.key === "ArrowDown" || e.key === "Enter" || e.key === " ")) {
        e.preventDefault();
        handleOpenChange(true);
      }
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      handleOpenChange(false);
      return;
    }
    if (!enabledOptions.length) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      const idx = enabledOptions.findIndex((o) => o.key === resolvedActiveKey);
      const next = enabledOptions[idx < 0 ? 0 : (idx + 1) % enabledOptions.length];
      if (next) setActiveKey(next.key);
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      const idx = enabledOptions.findIndex((o) => o.key === resolvedActiveKey);
      const next = enabledOptions[idx <= 0 ? enabledOptions.length - 1 : idx - 1];
      if (next) setActiveKey(next.key);
      return;
    }
    if (e.key === "Enter") {
      const target = enabledOptions.find((o) => o.key === resolvedActiveKey);
      if (target) {
        e.preventDefault();
        void commitSelection(target.kind === "auto" ? null : target.model.id);
      }
    }
  };

  const trigger =
    variant === "field" ? (
      <button
        type="button"
        role="combobox"
        aria-label={triggerAriaLabel || "Model"}
        aria-expanded={open}
        aria-controls={listboxId}
        aria-haspopup="listbox"
        disabled={disabled}
        onKeyDown={handleKeyDown}
        className="flex w-full items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-left text-sm text-[var(--text)] transition hover:border-[var(--border-strong)] focus:border-[var(--accent)] focus:outline-none disabled:cursor-not-allowed disabled:opacity-50"
      >
        <span className="flex min-w-0 flex-1 items-center gap-2">
          <span className="truncate font-medium">
            {selectedEntry || !value ? currentLabel : `${value} (unavailable)`}
          </span>
          {selectedEntry && (
            <span className="truncate text-xs text-[var(--text-muted)]">
              {providerDisplayName(canonicalProviderId(selectedEntry.provider))}
              {selectedEntry.connection_label ? ` · ${selectedEntry.connection_label}` : ""}
            </span>
          )}
        </span>
        <span className="flex shrink-0 items-center gap-1.5">
          {formatContextWindow(selectedEntry?.context_window) && (
            <span className="rounded bg-[var(--bg-subtle)] px-1.5 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">
              {formatContextWindow(selectedEntry?.context_window)}
            </span>
          )}
          <ChevronDown className="h-3.5 w-3.5 text-[var(--text-muted)]" />
        </span>
      </button>
    ) : (
      <button
        type="button"
        disabled={disabled}
        title={currentHealth ? `${currentLabel} (${currentHealth.detail})` : currentLabel}
        className="flex h-7 max-w-[240px] items-center gap-1.5 rounded-md px-2 text-[13px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-50"
      >
        <Sparkles className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]/80" />
        <span className="truncate">{currentLabel}</span>
        {currentHealth && currentHealth.tone !== "ok" && (
          <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${HEALTH_TONE_CLS[currentHealth.tone].dot}`} />
        )}
        <ChevronDown className="h-3 w-3 shrink-0 opacity-65" />
      </button>
    );

  return (
    <Popover.Root open={open} onOpenChange={handleOpenChange}>
      <Popover.Trigger asChild>{trigger}</Popover.Trigger>
      <Popover.Portal>
        <Popover.Content
          side={side}
          align={align}
          sideOffset={8}
          onKeyDown={handleKeyDown}
          className={`z-[60] flex flex-col overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] shadow-2xl ${
            variant === "field" ? "w-[min(420px,92vw)]" : "w-[340px] max-w-[92vw]"
          }`}
        >
          <div className="flex items-center gap-2 border-b border-[var(--border)] px-3 py-2">
            <Search className="h-3.5 w-3.5 shrink-0 text-[var(--text-muted)]" />
            <input
              autoFocus
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={`Search ${models.length} models or accounts…`}
              aria-label="Search models"
              className="w-full bg-transparent text-sm text-[var(--text)] placeholder:text-[var(--text-muted)] focus:outline-none"
            />
          </div>

          {allGroups.length >= 2 && (
            <div className="flex items-center gap-1 overflow-x-auto border-b border-[var(--border)] px-2.5 py-1.5">
              <button
                type="button"
                aria-pressed={activeProviderFilter === "all"}
                onClick={() => setProviderFilter("all")}
                className={`shrink-0 rounded-md px-2 py-0.5 text-xs font-medium transition ${
                  activeProviderFilter === "all"
                    ? "bg-[var(--accent-soft)] text-[var(--accent)]"
                    : "text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                }`}
              >
                All
              </button>
              {allGroups.map((pg) => (
                <button
                  key={pg.providerId}
                  type="button"
                  aria-pressed={activeProviderFilter === pg.providerId}
                  onClick={() => setProviderFilter(pg.providerId)}
                  className={`shrink-0 rounded-md px-2 py-0.5 text-xs font-medium transition ${
                    activeProviderFilter === pg.providerId
                      ? "bg-[var(--accent-soft)] text-[var(--accent)]"
                      : "text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                  }`}
                >
                  {pg.label}
                </button>
              ))}
            </div>
          )}

          <div
            id={listboxId}
            role="listbox"
            aria-label={triggerAriaLabel || "Models"}
            className="max-h-72 overflow-y-auto p-1.5 text-[13px]"
          >
            {allowAuto && (
              <button
                ref={(el) => {
                  optionRefs.current.auto = el;
                }}
                type="button"
                role="option"
                aria-selected={!value}
                aria-label={defaultLabel ? `Auto · ${defaultLabel}` : "Auto"}
                onMouseEnter={() => setActiveKey("auto")}
                onClick={() => void commitSelection(null)}
                className={`flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left ${
                  !value || resolvedActiveKey === "auto"
                    ? "bg-[var(--surface-active)] font-medium text-[var(--text)]"
                    : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                }`}
              >
                <span className="flex min-w-0 items-center gap-1.5 truncate">
                  <span>Auto</span>
                  {defaultLabel && (
                    <span className="truncate text-xs font-normal text-[var(--text-muted)]">
                      · {defaultLabel}
                    </span>
                  )}
                </span>
                {!value && <Check className="h-3.5 w-3.5 shrink-0 text-[var(--accent)]" />}
              </button>
            )}

            {filteredGroups.length === 0 && (
              <p className="px-2.5 py-4 text-center text-[var(--text-muted)]">No matching models</p>
            )}

            {filteredGroups.map((pg) => (
              <div key={pg.providerId} className="mt-1 first:mt-0">
                <div className="flex items-center justify-between px-2.5 pt-2 pb-1">
                  <span className="text-[11px] font-semibold uppercase tracking-wider text-[var(--text-muted)]">
                    {pg.label}
                  </span>
                  <span className="text-[11px] text-[var(--text-muted)]">
                    {includeUnavailable ? `${pg.readyCount}/${pg.totalCount} ready` : pg.totalCount}
                  </span>
                </div>
                {pg.accounts.map((acc) => (
                  <div key={acc.accountKey}>
                    {pg.accounts.length > 1 && (
                      <p className="px-3.5 py-1 text-[11px] font-medium text-[var(--text-muted)]">
                        {acc.label}
                      </p>
                    )}
                    {acc.models.map((model) => {
                      const active = model.id === value;
                      const focused = model.id === resolvedActiveKey;
                      const optionDisabled = !isModelSelectable(model, includeUnavailable);
                      const badge = formatHealthBadge(model.health);
                      const ctx = formatContextWindow(model.context_window);
                      const label = modelShortLabel(model);
                      const accessibleName = model.connection_label
                        ? `${label} · ${model.connection_label}`
                        : label;
                      const isDefault = Boolean(defaultModelId && model.id === defaultModelId);

                      return (
                        <button
                          key={model.id}
                          ref={(el) => {
                            optionRefs.current[model.id] = el;
                          }}
                          type="button"
                          role="option"
                          disabled={optionDisabled}
                          aria-disabled={optionDisabled}
                          aria-selected={active}
                          aria-label={accessibleName}
                          title={badge?.detail ?? model.id}
                          onMouseEnter={() => {
                            if (!optionDisabled) setActiveKey(model.id);
                          }}
                          onClick={() => {
                            if (!optionDisabled) void commitSelection(model.id);
                          }}
                          className={`flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left transition ${
                            optionDisabled
                              ? "cursor-not-allowed text-[var(--text-muted)] opacity-55"
                              : active || focused
                                ? "bg-[var(--surface-active)] font-medium text-[var(--text)]"
                                : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
                          }`}
                        >
                          <span className="flex min-w-0 flex-1 items-center gap-1.5">
                            <span className="truncate">{label}</span>
                            {isDefault && (
                              <span className="shrink-0 rounded bg-[var(--accent-soft)] px-1.5 py-0.5 text-[10px] font-medium text-[var(--accent)]">
                                Default
                              </span>
                            )}
                          </span>
                          <span className="flex shrink-0 items-center gap-1.5">
                            {ctx && (
                              <span className="rounded bg-[var(--bg-subtle)] px-1.5 py-0.5 font-mono text-[10px] text-[var(--text-muted)]">
                                {ctx}
                              </span>
                            )}
                            {badge && badge.tone !== "ok" ? (
                              <span className={`rounded px-1.5 py-0.5 text-[11px] ${HEALTH_TONE_CLS[badge.tone].badge}`}>
                                {badge.label}
                              </span>
                            ) : (
                              optionDisabled && (
                                <span className="text-[11px] text-[var(--text-muted)]">
                                  {model.supported === false ? "Unsupported" : "Setup required"}
                                </span>
                              )
                            )}
                            {active && <Check className="h-3.5 w-3.5 text-[var(--accent)]" />}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                ))}
              </div>
            ))}
          </div>

          {footer && (
            <div className="border-t border-[var(--border)] px-2 py-1.5" onClick={() => handleOpenChange(false)}>
              {footer}
            </div>
          )}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

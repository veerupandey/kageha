import { useAppStore } from "../../store/appStore";

const compact = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });
const full = new Intl.NumberFormat("en");

export function MeterChip({ sessionId }: { sessionId: string | null | undefined }) {
  const meter = useAppStore((s) => sessionId ? s.meterBySession[sessionId] : undefined);
  if (!meter) return null;
  const cost = meter.costUsd === undefined ? undefined : meter.costUsd > 0 && meter.costUsd < 0.01 ? "<$0.01" : `$${meter.costUsd.toFixed(2)}`;
  const parts = [
    meter.contextTokens && `ctx ${compact.format(meter.contextTokens)}`,
    meter.inputTokens && `in ${compact.format(meter.inputTokens)}`,
    meter.outputTokens && `out ${compact.format(meter.outputTokens)}`,
    meter.modelCalls && `${compact.format(meter.modelCalls)} ${meter.modelCalls === 1 ? "call" : "calls"}`,
    cost,
  ].filter(Boolean);
  if (!parts.length) return null;
  const title = `Context: ${full.format(meter.contextTokens ?? 0)} tokens · Input: ${full.format(meter.inputTokens)} tokens · Output: ${full.format(meter.outputTokens)} tokens · Cached: ${full.format(meter.cachedTokens)} tokens · Model calls: ${full.format(meter.modelCalls)}${meter.maxModelCalls ? ` / ${full.format(meter.maxModelCalls)}` : ""}${cost ? ` · Cost: ${cost}` : ""} · Elapsed: ${full.format((meter.activeMs ?? 0) / 1000)}s`;
  return <span className="text-[12px] text-[var(--text-muted)] whitespace-nowrap" title={title}>{parts.join(" · ").toLowerCase()}</span>;
}

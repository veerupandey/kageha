import * as Popover from "@radix-ui/react-popover";
import { useAppStore } from "../../store/appStore";

const compact = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });
const full = new Intl.NumberFormat("en");

export function MeterChip({ sessionId }: { sessionId: string | null | undefined }) {
  const meter = useAppStore((s) => sessionId ? s.meterBySession[sessionId] : undefined);
  const running = useAppStore((s) => {
    const run = sessionId ? s.runsById[sessionId] : undefined;
    return run?.status === "streaming" && run.turnId === meter?.turnId;
  });
  if (!meter?.modelCalls) return null;
  const { modelCalls: calls, inputReports, outputReports, cacheReports, inputTokens, outputTokens, cachedTokens } = meter;
  const rows = [
    ["Input", inputTokens, inputReports],
    ["Output", outputTokens, outputReports],
    ["Cache reads", cachedTokens, cacheReports],
  ] as const;
  const partial = inputReports !== calls || outputReports !== calls || inputTokens == null || outputTokens == null;
  const state = running && partial ? "Updating" : partial
    ? !inputReports && !outputReports && inputTokens == null && outputTokens == null ? "Usage unknown" : "Partial"
    : "";
  const cost = meter.costUsd == null ? null : meter.costUsd > 0 && meter.costUsd < 0.01 ? "<$0.01" : `$${meter.costUsd.toFixed(2)}`;
  const parts = [
    meter.contextTokens != null && `ctx ${compact.format(meter.contextTokens)}`,
    inputTokens != null && `in ${compact.format(inputTokens)}`,
    outputTokens != null && `out ${compact.format(outputTokens)}`,
    cost,
  ].filter(Boolean);
  const callsLabel = `${calls} ${calls === 1 ? "call" : "calls"}`;
  const reuse = !partial && cacheReports === calls && cachedTokens != null && inputTokens && cachedTokens <= inputTokens
    ? Math.round(100 * cachedTokens / inputTokens) : null;
  return (
    <Popover.Root>
      <Popover.Trigger title={cost ? `Token usage · Cost: ${cost}` : "Token usage"} className="rounded-md px-1 py-1 text-xs whitespace-nowrap text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
        aria-label={`Token usage, ${callsLabel} ${state}`}>
        {parts.length > 0 && <span className="hidden lg:inline">{parts.join(" · ")} · </span>}
        {callsLabel}{state && ` · ${state}`}
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Content align="end" sideOffset={6} collisionPadding={8} aria-label="Token usage"
          className="z-50 w-72 max-w-[95vw] space-y-3 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-4 text-xs text-[var(--text)] shadow-xl">
          <div className="flex justify-between"><strong>Token usage</strong>{callsLabel}</div>
          {meter.executionMode && <div>
            <strong className="capitalize">{meter.executionMode}</strong> · {meter.executionReason}
            {meter.remainingMs != null && <div>{Math.ceil(meter.remainingMs / 60000)} min of active time left · {Math.max(0,(meter.maxModelCalls ?? calls) - calls)} calls left</div>}
          </div>}
          <dl className="space-y-2 tabular-nums">
            {rows.map(([label, value, reports]) => (
              <div key={label} className="flex justify-between gap-2">
                <dt>{label}</dt>
                <dd>{value == null ? "Unknown" : full.format(value)}
                  <span className="text-[var(--text-secondary)]"> · {reports == null ? "Coverage unknown" : `${reports} of ${callsLabel} reported`}</span>
                </dd>
              </div>
            ))}
            {reuse != null && <div className="flex justify-between"><dt>Input served from cache</dt><dd>{reuse}%</dd></div>}
          </dl>
          {partial && <p className="text-[var(--text-secondary)]">{running ? "Waiting for usage reports." : "Totals include only reported tokens. Missing counts are unknown."}</p>}
          {meter.activeMs != null && <p>Active time {full.format(Math.round(meter.activeMs / 100) / 10)}s</p>}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

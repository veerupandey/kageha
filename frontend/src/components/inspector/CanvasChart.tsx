import { useState } from "react";

const color = (index: number) => `var(--chart-${index % 5 + 1})`;
type Point = [string | number, number];
type Hovered = { series: string; x: string | number; y: number; color: string };
const AXIS_UNITS: [number, string][] = [[1e9, "B"], [1e6, "M"], [1e3, "k"]];

function formatAxisNumber(n: number): string {
  const abs = Math.abs(n);
  for (const [unit, suffix] of AXIS_UNITS) {
    if (abs >= unit) return `${Number((n / unit).toFixed(1))}${suffix}`;
  }
  return String(Number(n.toPrecision(3)));
}

export function CanvasChart({ data, compact = false }: { data: Record<string, unknown>; compact?: boolean }) {
  const [hovered, setHovered] = useState<Hovered | null>(null);
  const hoverHandlers = (series: string, xVal: string | number, yVal: number, fill: string) => ({
    onMouseEnter: () => setHovered({ series, x: xVal, y: yVal, color: fill }),
    onMouseLeave: () => setHovered(null),
  });

  const kind = String(data.kind);
  const series: { name: string; points: Point[] }[] = (Array.isArray(data.series) ? data.series : []).flatMap((item) => {
    if (!item || !Array.isArray(item.points)) return [];
    const pts = (item.points as unknown[]).filter(
      (pt): pt is Point => Array.isArray(pt) && (typeof pt[0] === "string" || Number.isFinite(pt[0])) && Number.isFinite(pt[1]),
    );
    return [{ name: String(item.name ?? ""), points: pts }];
  });
  const points = series.flatMap((item) => item.points);
  if (!points.length) return <p className="text-xs text-[var(--text-muted)]">No chart data.</p>;
  const label = [data.yLabel, data.xLabel].filter(Boolean).join(" by ") || `${kind} chart`;

  if (kind === "pie") {
    const values = points.filter(([, value]) => value > 0);
    if (!values.length) return <p className="text-xs text-[var(--text-muted)]">No positive values.</p>;
    const max = Math.max(...values.map(([, value]) => value));
    const total = values.reduce((sum, [, value]) => sum + value / max, 0);
    let fraction = 0;
    const slices = values.map(([name, value]) => {
      const start = fraction * 2 * Math.PI - Math.PI / 2;
      const ratio = value / max / total;
      fraction += ratio;
      return { name, value, start, end: fraction * 2 * Math.PI - Math.PI / 2, ratio };
    });
    const pos = (a: number) => `${50 + 46 * Math.cos(a)},${50 + 46 * Math.sin(a)}`;

    return (
      <figure className="space-y-2">
        <svg viewBox="0 0 100 100" role="img" aria-label={label} className="mx-auto w-full max-w-48">
          {slices.map(({ name, value, start, end, ratio }, i) => {
            const fill = color(i);
            const handlers = hoverHandlers(String(name), `${Math.round(ratio * 100)}%`, value, fill);
            const tip = <title>{name}: {value}</title>;
            return ratio >= 1 ? (
              <circle key={i} cx="50" cy="50" r="46" fill={fill} {...handlers}>{tip}</circle>
            ) : (
              <path key={i} d={`M50,50 L${pos(start)} A46,46 0 ${ratio > 0.5 ? 1 : 0} 1 ${pos(end)} Z`} fill={fill} className="transition-opacity hover:opacity-85" {...handlers}>{tip}</path>
            );
          })}
        </svg>
        {hovered && (
          <p className="text-center text-meta tabular-nums text-[var(--text-secondary)]">
            <span className="font-medium text-[var(--text)]">{hovered.series}</span>: {hovered.y} ({hovered.x})
          </p>
        )}
        <Legend labels={values.map(([name, value]) => `${name} · ${value}`)} />
      </figure>
    );
  }

  const bars = kind === "bar";
  const area = kind === "area";
  const categories = [...new Set(points.map(([x]) => x))];
  const numeric = !bars && categories.every((x) => typeof x === "number");
  const indices = new Map(categories.map((x, i) => [x, i]));
  const xValues = numeric ? categories.map(Number) : [0, Math.max(0, categories.length - 1)];
  const yValues = points.map(([, y]) => y);
  if (bars || area) yValues.push(0);
  const [xMin, xMax] = [Math.min(...xValues), Math.max(...xValues)];
  const [yMin, yMax] = [Math.min(...yValues), Math.max(...yValues)];
  const plot = compact ? { left: 2, right: 398, top: 3, bottom: 45 } : { left: 52, right: 386, top: 10, bottom: 168 };
  const width = plot.right - plot.left;
  const band = width / Math.max(1, categories.length);
  const normalize = (value: number, min: number, max: number) => {
    const scale = Math.max(Math.abs(min), Math.abs(max), 1);
    return min === max ? 0.5 : (value / scale - min / scale) / (max / scale - min / scale);
  };
  const x = (val: Point[0]) =>
    bars ? plot.left + ((indices.get(val) ?? 0) + 0.5) * band
      : plot.left + width * normalize(numeric ? Number(val) : (indices.get(val) ?? 0), xMin, xMax);
  const y = (val: number) => plot.bottom - (plot.bottom - plot.top) * normalize(val, yMin, yMax);
  const baseline = y(Math.max(0, yMin));
  const barWidth = (band * 0.8) / Math.max(1, series.length);
  const xTicks = categories.length <= 6
    ? categories
    : [...new Set(Array.from({ length: 6 }, (_, i) => categories[Math.round((i * (categories.length - 1)) / 5)]))];
  const yMid = (yMin + yMax) / 2;

  return (
    <figure className="space-y-1.5">
      <svg viewBox={compact ? "0 0 400 48" : "0 0 400 202"} role="img" aria-label={label} className="w-full">
        {!compact && (
          <g fill="var(--text-secondary)" fontSize="12">
            {[plot.top, y(yMid)].map((gy, idx) => (
              <line key={idx} x1={plot.left} y1={gy} x2={plot.right} y2={gy} stroke="var(--border)" strokeDasharray="2 3" />
            ))}
            <path d={`M${plot.left},${plot.top} V${plot.bottom} H${plot.right}`} fill="none" stroke="var(--border-strong)" />
            {([[yMax, plot.top + 3], [yMid, y(yMid) + 3], [yMin, plot.bottom + 2]] as const).map(([val, ty], idx) => (
              <text key={idx} x={plot.left - 5} y={ty} textAnchor="end">{formatAxisNumber(val)}</text>
            ))}
            {xTicks.map((tick, idx) => (
              <text key={String(tick)} x={x(tick)} y={plot.bottom + 14} textAnchor={idx === 0 && !bars ? "start" : idx === xTicks.length - 1 && !bars ? "end" : "middle"}>
                {String(tick).slice(0, 12)}
              </text>
            ))}
            <text x={(plot.left + plot.right) / 2} y="198" textAnchor="middle">{String(data.xLabel ?? "")}</text>
            {data.yLabel != null && <text transform="translate(11 90) rotate(-90)" textAnchor="middle">{String(data.yLabel)}</text>}
          </g>
        )}
        {series.map((item, i) => {
          const ordered = numeric && !bars && kind !== "scatter" ? [...item.points].sort((a, b) => Number(a[0]) - Number(b[0])) : item.points;
          const path = ordered.map(([v, c]) => `${x(v)},${y(c)}`).join(" ");
          const fill = color(i);
          if (bars) {
            return (
              <g key={i} fill={fill}>
                {ordered.map(([v, c], j) => (
                  <rect key={j} x={x(v) - band * 0.4 + i * barWidth} y={Math.min(y(0), y(c))} width={barWidth} height={Math.abs(y(0) - y(c))} rx="1.5" className="transition-opacity hover:opacity-80" {...hoverHandlers(item.name, v, c, fill)}>
                    <title>{item.name} · {v}: {c}</title>
                  </rect>
                ))}
              </g>
            );
          }
          if (kind === "scatter" || ordered.length === 1) {
            return (
              <g key={i} fill={fill}>
                {ordered.map(([v, c], j) => (
                  <circle key={j} cx={x(v)} cy={y(c)} r="3" {...hoverHandlers(item.name, v, c, fill)}>
                    <title>{item.name} · {v}: {c}</title>
                  </circle>
                ))}
              </g>
            );
          }
          if (!ordered.length) return null;
          return (
            <g key={i}>
              {area && <polygon points={`${x(ordered[0][0])},${baseline} ${path} ${x(ordered[ordered.length - 1][0])},${baseline}`} fill={fill} fillOpacity="0.18" />}
              <polyline points={path} fill="none" stroke={fill} strokeWidth="2" strokeLinejoin="round" />
              {!compact && ordered.map(([v, c], j) => (
                <circle key={j} cx={x(v)} cy={y(c)} r={hovered?.series === item.name && hovered?.x === v ? "4" : "2.5"} fill={fill} className="cursor-pointer transition-all" {...hoverHandlers(item.name, v, c, fill)}>
                  <title>{item.name} · {v}: {c}</title>
                </circle>
              ))}
            </g>
          );
        })}
      </svg>
      {!compact && (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <Legend labels={series.map((item) => item.name)} />
          {hovered && (
            <span className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border)] bg-[var(--bg-subtle)] px-2 py-0.5 text-meta tabular-nums text-[var(--text-secondary)]">
              <span className="size-2 rounded-full" style={{ background: hovered.color }} />
              {hovered.series && <span>{hovered.series}</span>}
              <span className="text-[var(--text-muted)]">{String(hovered.x)}:</span>
              <span className="font-medium text-[var(--text)]">{hovered.y}</span>
            </span>
          )}
        </div>
      )}
    </figure>
  );
}

function Legend({ labels }: { labels: string[] }) {
  return (
    <ul className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-[var(--text-secondary)]">
      {labels.map((label, i) => (
        <li key={i} className="flex items-center gap-1">
          <span aria-hidden className="size-2 shrink-0 rounded-full" style={{ background: color(i) }} />
          {label}
        </li>
      ))}
    </ul>
  );
}

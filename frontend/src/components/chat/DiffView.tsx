export function looksLikeDiff(text: string): boolean {
  if (!text) return false;
  return (
    text.includes("\n@@ ") ||
    text.startsWith("@@ ") ||
    text.startsWith("--- ") ||
    text.startsWith("diff --git ")
  );
}

export function DiffView({ diff }: { diff: string }) {
  const lines = diff.split("\n");
  let added = 0;
  let removed = 0;
  for (const line of lines) {
    if (line.startsWith("+") && !line.startsWith("+++")) added++;
    else if (line.startsWith("-") && !line.startsWith("---")) removed++;
  }

  return (
    <div className="overflow-hidden rounded-xl border border-[var(--border)] bg-[var(--code-bg)] font-mono text-[12px] leading-5">
      {(added > 0 || removed > 0) && (
        <div className="flex items-center gap-2 border-b border-[var(--border)] bg-[var(--surface)] px-3 py-1 text-[11px]">
          <span className="text-[var(--text-muted)]">Diff</span>
          {added > 0 && <span className="text-[var(--success)]">+{added}</span>}
          {removed > 0 && <span className="text-[var(--danger)]">-{removed}</span>}
        </div>
      )}
      <div className="max-h-80 overflow-auto py-1">
        {lines.map((line, i) => {
          const isAdd = line.startsWith("+") && !line.startsWith("+++");
          const isDel = line.startsWith("-") && !line.startsWith("---");
          const isHunk = line.startsWith("@@") || line.startsWith("diff ") || line.startsWith("---") || line.startsWith("+++");
          return (
            <div
              key={i}
              className={`whitespace-pre px-3 ${
                isAdd
                  ? "bg-[var(--success-soft)] text-[var(--success)]"
                  : isDel
                    ? "bg-[var(--danger-soft)] text-[var(--danger)]"
                    : isHunk
                      ? "text-[var(--accent)]"
                      : "text-[var(--text-secondary)]"
              }`}
            >
              {line || " "}
            </div>
          );
        })}
      </div>
    </div>
  );
}

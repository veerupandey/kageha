import { useEffect, useState } from "react";
import { api } from "../../api/client";
import { Icon } from "../../lib/icons";

interface WorkItem {
  chat_id: string;
  title: string;
  state: "done" | "needs_review" | "in_progress" | "blocked" | "paused";
  completed: string[];
  next: string[];
  blockers: string[];
  file_count: number;
  updated_at: number;
}

const STATE = {
  done: "Done",
  needs_review: "Ready for review",
  in_progress: "In progress",
  blocked: "Blocked",
  paused: "Paused",
} as const;

const DATE = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });

export function TeamWorkLog({ teamId, onOpen }: { teamId: string; onOpen: (chatId: string) => void }) {
  const [items, setItems] = useState<WorkItem[] | null>(null);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [searchText, setSearchText] = useState("");
  const [query, setQuery] = useState("");

  useEffect(() => {
    const request = new AbortController();
    const params = new URLSearchParams({ team_id: teamId, q: query });
    void api<{ items: WorkItem[] }>(`/api/team-work-log?${params}`, { signal: request.signal })
      .then(({ items }) => { if (!request.signal.aborted) setItems(items); }, () => { if (!request.signal.aborted) setFailed(true); });
    return () => request.abort();
  }, [teamId, attempt, query]);

  const search = (value: string) => {
    const next = value.trim();
    if (next === query) return;
    setFailed(false);
    setItems(null);
    setQuery(next);
  };

  return (
    <section aria-label="Team work log" className="w-full border-t border-line pt-5 text-left">
      <div className="mb-3 flex items-center gap-2 text-ink">
        <Icon.Jobs size={16} className="text-accent" />
        <h2 className="text-sm font-semibold">Work log</h2>
      </div>
      {(query || items?.length) ? (
        <form role="search" aria-label="Search work log" className="mb-3 flex items-center gap-2" onSubmit={(event) => { event.preventDefault(); search(searchText); }}>
          <input type="search" aria-label="Search work log" maxLength={100} placeholder="Find past work" value={searchText}
            onChange={(event) => { setSearchText(event.target.value); if (!event.target.value) search(""); }}
            className="min-w-0 flex-1 rounded-md border border-line bg-surface px-2.5 py-1.5 text-sm text-ink focus-visible:outline-2 focus-visible:outline-accent" />
          <button type="submit" title="Search work log" aria-label="Search" className="ka-icon-btn h-8 w-8 shrink-0 text-accent"><Icon.Search size={15} /></button>
        </form>
      ) : null}
      {failed ? (
        <p className="text-sm text-muted" role="status">
          Couldn’t load the work log. {" "}
          <button type="button" className="text-accent underline underline-offset-2" onClick={() => { setFailed(false); setAttempt(value => value + 1); }}>Retry</button>
        </p>
      ) : items === null ? (
        <p className="text-sm text-muted" role="status">Loading work log…</p>
      ) : items.length === 0 ? (
        <p className="text-sm text-muted">{query ? "No work matches this search." : "Start a task and the team will save its work and next steps here."}</p>
      ) : (
        <div className="divide-y divide-line border-b border-line">
          {items.map((item, index) => {
            const date = new Date(item.updated_at * 1000);
            return (
              <details key={item.chat_id} open={index === 0} className="group/log">
                <summary className="flex cursor-pointer list-none flex-wrap items-center gap-x-3 gap-y-1 rounded py-3 [&::-webkit-details-marker]:hidden focus-visible:outline-2 focus-visible:outline-accent">
                  <Icon.ChevronRight size={14} className="shrink-0 text-muted group-open/log:rotate-90" />
                  <span className="min-w-0 flex-1 break-words text-sm font-semibold text-ink">{item.title}</span>
                  <span className="text-xs font-medium text-accent">{STATE[item.state]}</span>
                  <time dateTime={date.toISOString()} className="text-xs tabular-nums text-faint">{DATE.format(date)}</time>
                </summary>
                <div className="ml-2 border-l-2 border-accent/25 pb-4 pl-4">
                  {([
                    ["Next", item.next], ["Blocked by", item.blockers], ["Completed", item.completed],
                  ] as const).map(([label, lines]) => lines.length > 0 && (
                    <div key={label} className="mb-2 grid gap-x-4 gap-y-1 sm:grid-cols-[6rem_1fr]">
                      <h3 className="text-xs font-medium leading-6 text-faint">{label}</h3>
                      <ul className="space-y-1 text-sm leading-6 text-ink">
                        {lines.map((line, lineIndex) => <li key={lineIndex} className="break-words">{line}</li>)}
                      </ul>
                    </div>
                  ))}
                  <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1">
                    <button type="button" onClick={() => onOpen(item.chat_id)} className="inline-flex items-center gap-1.5 rounded text-xs font-semibold text-accent hover:underline focus-visible:outline-2 focus-visible:outline-accent">
                      Open chat <Icon.Forward size={13} />
                    </button>
                    {item.file_count > 0 && <span className="text-xs text-faint">{item.file_count} {item.file_count === 1 ? "file" : "files"}</span>}
                  </div>
                </div>
              </details>
            );
          })}
        </div>
      )}
    </section>
  );
}

import { Icon } from "../lib/icons";
import { useWorkInbox } from "../lib/useWorkInbox";
import { appWorkspacePath, followWorkLink } from "../lib/urlSync";
import { inboxDeliveryLabel, inboxFileLink, inboxTaskLink } from "../lib/workInbox";

const actions = {
  browser: { label: "Open browser", icon: Icon.Globe },
  question: { label: "Answer question", icon: Icon.Message },
  approval: { label: "Review approval", icon: Icon.Shield },
};

export function WorkInboxPanel() {
  const { snapshot, unavailable, refresh } = useWorkInbox(true);
  const base = appWorkspacePath();
  const title = useRef<HTMLHeadingElement>(null);
  useEffect(() => title.current?.focus({ preventScroll: true }), []);

  const resultTotals = new Map<string, number>();
  for (const result of snapshot?.results || []) {
    resultTotals.set(result.session, (resultTotals.get(result.session) ?? 0) + 1);
  }
  const remainingResults = new Map(resultTotals);

  return (
    <main className="ka-work-inbox" aria-labelledby="work-inbox-title">
      <div className="ka-work-inbox-inner">
        <header className="ka-work-inbox-header">
          <h1 id="work-inbox-title" ref={title} tabIndex={-1}>Work Inbox</h1>
          <button type="button" className="ka-inbox-refresh" onClick={refresh}>
            <Icon.Reload size={16} /> Refresh
          </button>
        </header>
        {unavailable && <p role="status" className="ka-inbox-notice">{snapshot
          ? "Couldn’t refresh the inbox. Showing the last available status."
          : "Couldn’t load the inbox. Try refreshing."}</p>}
        {!snapshot && !unavailable && <p role="status" className="ka-inbox-empty">Loading work…</p>}
        {snapshot && (
          <div className="ka-inbox-columns">
            <section className="ka-inbox-section" aria-labelledby="inbox-needs-you">
              <h2 id="inbox-needs-you">Needs you</h2>
              {snapshot.attention.length ? (
                <ul className="ka-inbox-list ka-inbox-attention">
                  {snapshot.attention.map(task => {
                    const action = actions[task.kind];
                    if (!action) return null;
                    return (
                      <li key={`${task.session}:${task.id}`} className="ka-inbox-row">
                        <span className="ka-inbox-row-icon"><action.icon size={17} /></span>
                        <div className="ka-inbox-row-copy">
                          <h3>{task.title}</h3>
                          {task.kind === "browser" && <p>{task.detail}</p>}
                        </div>
                        <a className="ka-inbox-action" href={inboxTaskLink(task, base)} onClick={followWorkLink}>
                          {action.label}<Icon.Forward size={15} />
                        </a>
                      </li>
                    );
                  })}
                </ul>
              ) : <p className="ka-inbox-empty">Nothing needs your input right now.</p>}
            </section>
            <section className="ka-inbox-section" aria-labelledby="inbox-results">
              <h2 id="inbox-results">Results</h2>
              {!snapshot.phone_available && <p role="status" className="ka-inbox-notice">iMessage receipts are unavailable. Showing the last recorded status.</p>}
              {snapshot.results.length ? (
                <ul className="ka-inbox-list">
                  {snapshot.results.map(task => {
                    const status = inboxDeliveryLabel(task.channel, task.delivery);
                    const total = resultTotals.get(task.session) ?? 1;
                    const sequence = remainingResults.get(task.session) ?? 1;
                    remainingResults.set(task.session, sequence - 1);
                    return (
                      <li key={`${task.session}:${task.id}`} className="ka-inbox-row">
                        <span className="ka-inbox-row-icon"><Icon.File size={17} /></span>
                        <div className="ka-inbox-row-copy">
                          <h3>{task.title}</h3>
                          {total > 1 && <p>Saved result {sequence} of {total}</p>}
                          {status && <p className="ka-inbox-delivery" data-state={task.delivery}>{status}</p>}
                          {task.files.length > 0 && (
                            <ul className="ka-inbox-files" aria-label="Saved files">
                              {task.files.map(file => {
                                const link = inboxFileLink(task.session, file, base === "/workspace");
                                const name = file.path.split("/").at(-1);
                                return <li key={file.path}>{link
                                  ? <a href={link} target="_blank" rel="noopener noreferrer"><Icon.External size={13} />{name}</a>
                                  : <span>{name} <small>{file.href && file.sha256 ? "Available in Personal" : "Saved version unavailable"}</small></span>}</li>;
                              })}
                            </ul>
                          )}
                        </div>
                        <a className="ka-inbox-action" href={inboxTaskLink(task, base)} onClick={followWorkLink}>
                          {task.turn ? "Open result" : "Open task"}<Icon.Forward size={15} />
                        </a>
                      </li>
                    );
                  })}
                </ul>
              ) : <p className="ka-inbox-empty">No results are ready yet.</p>}
            </section>
          </div>
        )}
      </div>
    </main>
  );
}
import { useEffect, useRef } from "react";

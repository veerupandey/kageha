import { inboxDeliveryLabel, inboxFileLink, inboxTaskLink } from "../src/lib/workInbox";
import { useWorkInbox } from "../src/lib/useWorkInbox";

export function WorkInbox({ paired, openWorkspace }: { paired: boolean; openWorkspace: () => void }) {
  const { snapshot, unavailable, refresh } = useWorkInbox(paired);

  if (!paired) return (
    <section>
      <h1>Work inbox</h1>
      <p>Pair this device with your workspace to see its work.</p>
      <button onClick={openWorkspace}>Pair workspace</button>
    </section>
  );

  return (
    <section className="work-inbox">
      <div className="spread">
        <h1>Work inbox</h1>
        <button className="plain" onClick={() => refresh()}>Refresh</button>
      </div>
      {unavailable && (
        <p role="status">{snapshot
          ? "Couldn’t refresh the inbox. Showing the last available status."
          : "Couldn’t load the inbox. Try refreshing."}</p>
      )}
      {!snapshot && !unavailable && <p role="status">Loading work…</p>}
      {snapshot && (
        <>
          <h2>Needs you</h2>
          {snapshot.attention.length ? (
            <ul className="work-inbox-rows">
              {snapshot.attention.map(task => (
                <li key={task.id}>
                  <div><strong>{task.title}</strong><span>{task.detail}</span></div>
                  <a href={inboxTaskLink(task, "/workspace")}>
                    {task.kind === "browser" ? "Open browser" : "Open run"}
                  </a>
                </li>
              ))}
            </ul>
          ) : <p>No work needs your input right now.</p>}
          <h2>Results</h2>
          {!snapshot.phone_available && <p role="status">iMessage receipts are unavailable. Showing the last recorded status.</p>}
          {snapshot.results.length ? (
            <ul className="work-inbox-rows">
              {snapshot.results.map(task => {
                const delivery = inboxDeliveryLabel(task.channel, task.delivery);
                return (
                  <li key={task.id}>
                    <div>
                      <strong>{task.title}</strong>
                      {delivery && <span>{delivery}</span>}
                      {task.files.length > 0 && (
                        <ul className="work-result-files">
                          {task.files.map(({path, sha256, href}) => {
                            const name = path.split("/").at(-1);
                            const link = inboxFileLink(task.session, { path, sha256, href }, true);
                            return <li key={path}>{link
                              ? <a href={link}>{name}</a>
                              : <span>{name} · Saved version unavailable</span>
                            }</li>;
                          })}
                        </ul>
                      )}
                    </div>
                    <a href={inboxTaskLink(task, "/workspace")}>Open run</a>
                  </li>
                );
              })}
            </ul>
          ) : <p>No results are ready yet.</p>}
        </>
      )}
    </section>
  );
}

import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { ZohoSettings } from "./ZohoSettings";
import { WorkInbox } from "./WorkInbox";
import { InstagramSettings, instagramOAuthDraft, instagramOAuthState } from "./InstagramSettings";
import { EmailCommandSettings, type EmailCommandStatus } from "../src/components/EmailCommandSettings";
import "./personal.css";

type Errand = {
  id: number;
  kind: string;
  request: string;
  state: string;
  revision: number;
  confirmation?: string;
};
const communicationOptions = {
  tone: ["warm", "direct"],
  format: ["brief", "detailed", "bullets"],
  updates: ["milestones", "final only"],
} as const;
const communicationLabels = { tone: "Tone", format: "Answer format", updates: "Progress updates" };
type CommunicationKey = keyof typeof communicationOptions;
type Communication = {
  key: CommunicationKey;
  value: string;
  origin: "explicit" | "learned";
  source: { kind: "tasks" | "desk" | "message"; ids?: number[] };
};
type Desk = {
  workspace?: boolean;
  errands: Errand[];
  preferences: { id: number; value: string }[];
  communication?: Communication[];
  tasks?: { id: number; objective: string; revision: number; state: string; progress: string; verification?: string }[];
  muted: boolean;
  monitoring: boolean;
  monitor_health?: { source: "gmail" | "calendar"; status: "ready" | "connection" | "unavailable" }[];
  line: string;
  quiet: [number, number];
  timezone: string;
};
type Event = {
  id: number;
  kind: string;
  note: string;
  source?: string;
  at: number;
};
type ReadAccess = {
  state: "ready" | "disconnected" | "reconnect" | "provider_disabled" | "forbidden" | "rate_limited" | "unavailable";
  checkedAt: number;
};
type Connection = {
  name: string;
  label?: string;
  kind?: string;
  needsReconnect?: boolean;
  configured?: boolean;
  connected?: boolean;
  pending?: boolean;
  unavailable?: boolean;
  contentAccess?: boolean;
  contentRecovery?: boolean;
  metadataRecovery?: boolean;
  calendarOutageRecovery?: boolean;
  accountEmail?: string;
  pairedWorkspace?: boolean;
  readAccess?: ReadAccess;
};
type Capabilities = {
  models: string[];
  current: string;
  pinned: boolean;
  imageReady: boolean | null;
};
class RequestError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}
async function api<T>(action: string, data: object): Promise<T> {
  const res = await fetch("/api/personal/" + action, {
    method: "POST",
    credentials: "same-origin",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(data),
  });
  if (!res.ok) {
    const reason = await res.json().catch(() => ({}));
    throw new RequestError(
      res.status,
      reason.error || "Couldn’t reach your assistant. Try again.",
    );
  }
  return res.json();
}
const label = (value: string) =>
  ({
    researching: "Finding options",
    amending: "Updating",
    cancel_requested: "Cancellation requested",
    needs_decision: "Needs your decision",
    reconciling: "Checking with the vendor",
  })[value] || value.replaceAll("_", " ");
const names: Record<string, string> = {
  gmail: "Gmail",
  "google-calendar": "Google Calendar",
  "google-drive": "Google Drive",
};
function readAccessStatus(c: Connection) {
  switch (c.readAccess?.state) {
    case "ready":
      return c.name === "gmail" ? "Mailbox read verified" : c.name === "google-calendar"
        ? "Calendar read verified" : "File metadata read verified";
    case "provider_disabled":
      return `${c.label || names[c.name]} API is disabled for this Google Cloud project.`;
    case "disconnected":
    case "reconnect":
      return "Reconnect required for read access";
    case "forbidden":
      return "Google denied read access.";
    case "rate_limited":
      return "Google limited read requests. Try again shortly.";
    case "unavailable":
      return "Read access was unavailable at the last check.";
    default:
      return "Signed in · read access unchecked";
  }
}
const title = (e: Errand) =>
  e.kind === "dinner" ? "Dinner reservation" : "Service appointment";
const readDeskFragment = () => new URLSearchParams(location.hash.slice(1));
type ConnectionLink = { connection: string; recovery: string | null };
const validRecoveryToken = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i;
function instagramDraftFrom(value: string | null) {
  return value && validRecoveryToken.test(value) ? value.toLowerCase() : null;
}
function connectionFromFragment(fragment: URLSearchParams): ConnectionLink | null {
  const connection = fragment.get("connection");
  if (!connection || (!Object.hasOwn(names, connection) && connection !== "zoho-mail")) return null;
  const recovery = fragment.get("recovery");
  return { connection, recovery: recovery && validRecoveryToken.test(recovery) ? recovery : null };
}
const ask = <T,>(payload: object) => api<T>("desk", payload);
const emailCommands = (change?: object) => ask<EmailCommandStatus>({op:"email_commands",change});

type ReferenceStatus = { state: "waiting" | "received"; request: string };
const referenceLimit = 16 * 1024 * 1024;
const referenceVideoMime: Record<string, string> = {
  mp4: "video/mp4",
  mov: "video/quicktime",
  m4v: "video/x-m4v",
  webm: "video/webm",
};
const readReferenceToken = () => readDeskFragment().get("reference");
const validReferenceToken = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i;
function referenceUnavailable(error: unknown) {
  return error instanceof RequestError && [404, 409, 410].includes(error.status);
}
function referenceData(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    const unreadable = () => reject(Error("Couldn’t read this video. Choose it again."));
    reader.onload = () => {
      const data = typeof reader.result === "string" && reader.result.split(",", 2)[1];
      if (data) resolve(data);
      else unreadable();
    };
    reader.onerror = reader.onabort = unreadable;
    reader.readAsDataURL(file);
  });
}
function ReferenceUpload({ token, line }: { token: string; line: string }) {
  const valid = validReferenceToken.test(token);
  const [status, setStatus] = useState<ReferenceStatus | "loading" | "unavailable" | "error">(
    valid ? "loading" : "unavailable",
  );
  const [retry, setRetry] = useState(0);
  const [file, setFile] = useState<File | null>(null);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!valid) return;
    let active = true;
    void ask<ReferenceStatus>({ op: "reference_status", token }).then(result => {
      if (active) setStatus(result);
    }).catch(error => {
      if (!active) return;
      if (referenceUnavailable(error)) setStatus("unavailable");
      else {
        setError("Couldn’t open this upload request. Try again.");
        setStatus("error");
      }
    });
    return () => { active = false; };
  }, [token, valid, retry]);

  const extension = file && /\.(mp4|mov|m4v|webm)$/i.exec(file.name)?.[1].toLowerCase();
  const mime = extension ? referenceVideoMime[extension] : undefined;
  const invalidFile = file && (!mime ? "Choose an MP4, MOV, M4V or WebM video."
    : file.size === 0 ? "This video is empty. Choose another file."
    : file.size > referenceLimit ? "Choose a video no larger than 16 MiB." : "");
  async function sendVideo() {
    if (typeof status === "string" || status.state !== "waiting" || !file || !mime || invalidFile || sending) return;
    setSending(true);
    setError("");
    try {
      const data = await referenceData(file);
      const result = await api<{ received: boolean }>("reference-upload", { token, name: file.name, mime, data });
      if (result.received !== true) throw Error("The upload wasn’t confirmed. Try again.");
      setFile(null);
      setStatus({ ...status, state: "received" });
    } catch (error) {
      if (referenceUnavailable(error)) {
        setFile(null);
        setStatus("unavailable");
      } else setError(error instanceof Error ? error.message : "Couldn’t upload this video. Try again.");
    } finally {
      setSending(false);
    }
  }

  return (
    <section className="welcome" aria-labelledby="reference-title">
      <h1 id="reference-title">Upload a reference video</h1>
      {status === "loading" && <p role="status">Opening the saved request…</p>}
      {status === "unavailable" && (
        <>
          <p role="status">This upload link is no longer available. Open the latest request in iMessage.</p>
          <a className="button" href={`sms:${line}`}>Open iMessage</a>
        </>
      )}
      {status === "error" && (
        <>
          <p role="alert">{error}</p>
          <button type="button" onClick={() => { setStatus("loading"); setRetry(value => value + 1); }}>Try again</button>
        </>
      )}
      {typeof status !== "string" && (
        <>
          <blockquote>{status.request}</blockquote>
          {status.state === "received" ? (
            <>
              <p role="status">Video received. Kageha will continue the saved request and send the result in iMessage.</p>
              <a className="button" href={`sms:${line}`}>Open iMessage</a>
            </>
          ) : (
            <>
              <p>Upload the requested video to continue your saved task. The result will arrive in iMessage.</p>
              <form onSubmit={event => { event.preventDefault(); void sendVideo(); }} aria-busy={sending}>
                <label>
                  Reference video
                  <input
                    type="file"
                    accept=".mp4,.mov,.m4v,.webm,video/mp4,video/quicktime,video/x-m4v,video/webm"
                    aria-describedby={invalidFile ? "reference-video-help reference-video-error" : "reference-video-help"}
                    aria-invalid={!!invalidFile || undefined}
                    disabled={sending}
                    onChange={event => { setFile(event.target.files?.[0] || null); setError(""); }}
                  />
                </label>
                <small id="reference-video-help">MP4, MOV, M4V or WebM. Up to 16 MiB.</small>
                {invalidFile && <p id="reference-video-error" role="alert">{invalidFile}</p>}
                {error && <p role="alert">{error}</p>}
                <button disabled={!file || !!invalidFile || sending}>Upload video</button>
                {sending && <p role="status">Uploading video…</p>}
              </form>
            </>
          )}
        </>
      )}
    </section>
  );
}

export function App() {
  const [initial] = useState(readDeskFragment);
  const invite = initial.get("invite");
  const instagramReturn = initial.get("instagram") === "1";
  const [instagramDraftId, setInstagramDraftId] = useState(() => instagramDraftFrom(initial.get("instagram")));
  const [connectionLink, setConnectionLink] = useState(() => connectionFromFragment(initial));
  const requestedConnection = connectionLink?.connection;
  const connectionRecovery = connectionLink?.recovery;
  const [deleting, setDeleting] = useState(false),
    [confirmation, setConfirmation] = useState(""),
    [deleted, setDeleted] = useState(false);
  const [desk, setDesk] = useState<Desk>(),
    [auth, setAuth] = useState(false),
    [inviter, setInviter] = useState(""),
    [phone, setPhone] = useState(""),
    [code, setCode] = useState(""),
    [pairing, setPairing] = useState<{ line: string; message: string }>(),
    [challenge, setChallenge] = useState("");
  const [selected, select] = useState(Number(initial.get("errand")) || 0),
    [events, setEvents] = useState<Event[]>([]),
    [tab, setTab] = useState(
      initial.has("workspace") ? "workspace" : initial.has("inbox") ? "inbox" : initial.has("settings") || !!requestedConnection || initial.has("google") || instagramReturn || instagramDraftId ? "settings" : "errands",
    );
  const [connections, setConnections] = useState<Connection[]>([]),
    [connectionNotice, setConnectionNotice] = useState(""),
    [capabilities, setCapabilities] = useState<Capabilities>(),
    [busy, setBusy] = useState(false),
    [error, setError] = useState(""),
    [note, setNote] = useState("");
  const connectionRead = useRef(0);
  const currentConnectionLink = useRef(connectionLink);
  const connectionNavigation = useRef(0);
  const [preferences, setPreferences] = useState(""),
    [ready, setReady] = useState(false);
  const [workspaceCode, setWorkspaceCode] = useState("");
  const [referenceToken, setReferenceToken] = useState(readReferenceToken);
  function selectConnectionLink(next: ConnectionLink | null) {
    const previous = currentConnectionLink.current;
    if (next?.connection === previous?.connection && next?.recovery === previous?.recovery) return;
    currentConnectionLink.current = next;
    connectionNavigation.current++;
    connectionRead.current++;
    setConnectionLink(next);
    setConnections([]);
    setConnectionNotice("");
    setError("");
  }
  useEffect(() => {
    const followDeskLink = () => {
      const fragment = readDeskFragment();
      setReferenceToken(fragment.get("reference"));
      const link = connectionFromFragment(fragment);
      const draftId = instagramDraftFrom(fragment.get("instagram"));
      selectConnectionLink(link);
      setInstagramDraftId(draftId);
      if (link || draftId) setTab("settings");
    };
    window.addEventListener("hashchange", followDeskLink);
    return () => window.removeEventListener("hashchange", followDeskLink);
  }, []);
  const workspaceSession = initial.get("session");
  useEffect(() => {
    if (requestedConnection && connections.some(connection=>connection.name === requestedConnection))
      document.getElementById("connection-" + requestedConnection)?.scrollIntoView?.({block:"center"});
  }, [connections, requestedConnection]);
  const workspaceQuery = new URLSearchParams();
  const workspaceKey = /^[a-zA-Z0-9_-]{1,128}$/;
  if (workspaceSession && workspaceKey.test(workspaceSession)) {
    workspaceQuery.set("session", workspaceSession);
    const turn = initial.get("turn");
    const item = initial.get("workItem");
    const focus = initial.get("focus");
    if (turn && item && workspaceKey.test(turn) && workspaceKey.test(item) &&
        (focus === "question" || focus === "result")) {
      workspaceQuery.set("turn", turn);
      workspaceQuery.set("workItem", item);
      workspaceQuery.set("focus", focus);
    }
  }
  const workspaceUrl = "/workspace/" + (workspaceQuery.size ? "?" + workspaceQuery : "");
  const taskLink = initial.has("workspace") && workspaceQuery.has("session");
  async function load() {
    try {
      const data = await ask<Desk>({ op: "list" });
      setDesk(data);
      setAuth(true);
      if (data.workspace && taskLink) {
        location.replace(workspaceUrl);
        return;
      }
      if (invite) {
        const fragment = readDeskFragment();
        if (fragment.has("invite")) {
          fragment.delete("invite");
          history.replaceState(null, "", location.pathname + (fragment.size ? "#" + fragment : ""));
        }
      }
    } catch (e) {
      if (e instanceof RequestError && e.status === 403) {
        setAuth(false);
        setDesk(undefined);
      } else throw e;
    } finally {
      setReady(true);
    }
  }
  function report(e: unknown) {
    setError(e instanceof Error ? e.message : "Please try again.");
  }
  async function act(fn: () => Promise<void>) {
    const navigation = connectionNavigation.current;
    setError("");
    setBusy(true);
    try {
      await fn();
    } catch (e) {
      if (navigation === connectionNavigation.current) report(e);
    } finally {
      setBusy(false);
    }
  }
  async function connectAccount(c: Connection, operation: "connect" | "disconnect", content = false) {
    const navigation = connectionNavigation.current;
    const recovery = requestedConnection === c.name ? connectionRecovery : null;
    const r = await ask<{ url?: string }>({
      op: operation, connection: c.name, ...(recovery && {recovery}), ...(content && {enable_drive_content:true}),
    });
    if (navigation !== connectionNavigation.current) return;
    if (!r.url) { await load(); return; }
    const url = new URL(r.url);
    const state = url.searchParams.get("state");
    if (url.origin !== "https://accounts.google.com" || !state) throw Error("Invalid Google sign-in link.");
    sessionStorage.setItem("personal-oauth-" + c.name,state);
    if (recovery) sessionStorage.setItem("personal-recovery-" + c.name,recovery);
    else sessionStorage.removeItem("personal-recovery-" + c.name);
    location.assign(url.href);
  }
  async function checkReadAccess(c: Connection) {
    const navigation = connectionNavigation.current;
    const recovery = requestedConnection === c.name ? connectionRecovery : null;
    const { access, resume_requested } = await ask<{ access: ReadAccess, resume_requested?: boolean }>({
      op: "check_connection_access", connection: c.name, ...(recovery && {recovery}),
    });
    if (navigation !== connectionNavigation.current) return;
    // An earlier settings refresh may still have the pre-check snapshot.
    connectionRead.current++;
    const reconnect = access.state === "reconnect" || access.state === "disconnected";
    setConnections(current => current.map(row => {
      if (row.name !== c.name) return row;
      if (row.calendarOutageRecovery) return {...row,readAccess:access,
        connected:access.state === "ready" || row.connected,needsReconnect:reconnect,calendarOutageRecovery:!reconnect};
      return row.connected ? {...row,readAccess:access} : row;
    }));
    if (resume_requested) setConnectionNotice("Resume queued. Kageha will continue the saved request.");
  }
  useEffect(() => {
    async function enter() {
      if (instagramReturn) {
        const state = initial.get("state");
        const code = initial.get("code");
        const expected = sessionStorage.getItem(instagramOAuthState);
        const validState = !!state && expected === state;
        const draftId = validState ? instagramDraftFrom(sessionStorage.getItem(instagramOAuthDraft)) : null;
        sessionStorage.removeItem(instagramOAuthState);
        sessionStorage.removeItem(instagramOAuthDraft);
        setInstagramDraftId(draftId);
        history.replaceState(null, "", location.pathname + (draftId ? "#instagram=" + draftId : "#settings"));
        if (validState && code && !initial.has("error")) {
          try { await ask({op:"instagram_callback",state,code}); }
          catch (error) { report(error); }
        } else setError("Meta sign-in did not finish. Connect Instagram to try again.");
      }
      const service = initial.get("google");
      if (service) {
        const state = initial.get("state"),
          code = initial.get("code");
        const expected = sessionStorage.getItem("personal-oauth-" + service);
        const recovery = sessionStorage.getItem("personal-recovery-" + service);
        sessionStorage.removeItem("personal-oauth-" + service);
        sessionStorage.removeItem("personal-recovery-" + service);
        const scoped = recovery && validRecoveryToken.test(recovery) ? recovery : null;
        const fragment = new URLSearchParams({ connection: service });
        if (scoped) fragment.set("recovery", scoped);
        history.replaceState(null, "", location.pathname + "#" + fragment);
        selectConnectionLink(connectionFromFragment(fragment));
        const navigation = connectionNavigation.current;
        if (
          !state ||
          !expected ||
          state !== expected ||
          !code ||
          initial.has("error")
        ) {
          setError("Google sign-in did not finish. Tap Connect to try again.");
        } else {
          try {
            const connected = await ask<{ resume_requested?: boolean }>({
              op: "google_callback",
              connection: service,
              state,
              code,
            });
            if (connected.resume_requested && navigation === connectionNavigation.current) {
              fragment.delete("recovery");
              history.replaceState(null, "", location.pathname + "#" + fragment);
              selectConnectionLink(connectionFromFragment(fragment));
              setConnectionNotice("Resume queued. Kageha will continue the saved request.");
            }
          } catch {
            if (navigation === connectionNavigation.current) setError(
              "Google sign-in could not finish. Tap Connect to try again.",
            );
          }
        }
      }
      await load();
    }
    void enter().catch(report);
    if (invite)
      void api<{ inviter: string }>("invite", { invite })
        .then((r) => setInviter(r.inviter))
        .catch(report);
  }, []);
  useEffect(() => {
    if (!auth) return;
    const id = setInterval(() => {
      if (!document.hidden) void load().catch(report);
    }, 15000);
    return () => clearInterval(id);
  }, [auth]);
  useEffect(() => {
    if (!auth || !selected || referenceToken !== null) {
      setEvents([]);
      return;
    }
    let live = true;
    void ask<{ events: Event[] }>({ op: "history", errand: selected })
      .then((r) => {
        if (live) setEvents(r.events);
      })
      .catch(report);
    return () => {
      live = false;
    };
  }, [auth, selected, desk, referenceToken]);
  useEffect(() => {
    if (!auth || tab !== "settings" || referenceToken !== null) return;
    let live = true;
    const read = ++connectionRead.current;
    void ask<{ connections: Connection[] }>({ op: "connections", ...(connectionRecovery && {
      connection:requestedConnection,recovery:connectionRecovery,
    }) })
      .then((r) => {
        if (live && read === connectionRead.current) setConnections(r.connections);
      })
      .catch(error => {
        if (live && read === connectionRead.current) report(error);
      });
    void ask<Capabilities>({ op: "capabilities" })
      .then((r) => {
        if (live) setCapabilities(r);
      })
      .catch(report);
    return () => {
      live = false;
    };
  }, [auth, tab, desk, connectionLink, referenceToken]);
  function choose(id: number) {
    select(id);
    setNote("");
    setEvents([]);
    history.replaceState(null, "", id ? "#errand=" + id : location.pathname);
  }
  async function update(payload: object) {
    await ask({ ...payload, key: crypto.randomUUID() });
    await load();
  }
  const entry = desk?.errands.find((e) => e.id === selected);
  const messages = desk
    ? "sms:" + desk.line + "&body=" + encodeURIComponent("Hi Kageha!")
    : "#";
  if (deleted)
    return (
      <main>
        <h1>Deletion requested</h1>
        <p>
          Your assistant is suspended. The operator will remove your private
          instance and its backups.
        </p>
      </main>
    );
  return (
    <main>
      <header>
        <a className="brand" href="/personal/">
          Kageha <em>Personal</em>
        </a>
        {auth && (
          <button
            className="plain"
            disabled={busy}
            onClick={() =>
              act(async () => {
                await api("logout", {});
                location.assign("/personal/");
              })
            }
          >
            Sign out
          </button>
        )}
      </header>
      {error && (
        <p role="alert">
          {error}{" "}
          <button className="plain" onClick={() => setError("")}>
            Dismiss
          </button>
        </p>
      )}
      {!ready ? (
        <p role="status">Opening your desk…</p>
      ) : !auth ? (
        <section className="welcome">
          <h1>
            {challenge
              ? pairing
                ? "Verify with iMessage"
                : "Check your messages"
              : inviter
                ? inviter + " invited you."
                : taskLink
                  ? "Sign in to open your Kageha task"
                  : "Your personal assistant"}
          </h1>
          <p>
            {challenge
              ? pairing
                ? taskLink
                  ? "Send the prefilled sign-in message from your enrolled number, then return to this tab to open the task."
                  : "Send the prefilled iMessage from your enrolled number. Then return here to open your desk."
                : "Enter the code sent to your phone."
              : invite
                ? "Verify your number to start your private conversation with Kageha."
                : referenceToken !== null
                  ? "Verify your enrolled phone number to upload the requested reference."
                  : instagramDraftId
                    ? "Verify your enrolled phone number to review this Instagram draft."
                    : taskLink
                      ? "Verify your enrolled phone number to view the task in Kageha Web."
                      : "Use your enrolled phone number to open your errands and preferences."}
          </p>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void act(async () => {
                if (!challenge) {
                  const r = await api<{
                    challenge: string;
                    line?: string;
                    message?: string;
                  }>("start", {
                    phone,
                    invite,
                  });
                  setPairing(
                    r.line && r.message
                      ? { line: r.line, message: r.message }
                      : undefined,
                  );
                  setChallenge(r.challenge);
                } else {
                  try {
                    await api("verify", { challenge, code });
                  } catch (e) {
                    if (
                      pairing &&
                      e instanceof RequestError &&
                      e.status === 403
                    )
                      throw Error(
                        "The sign-in message hasn’t arrived or has expired. Send it from your enrolled number and try again.",
                      );
                    throw e;
                  }
                  await load();
                  const file = initial.get("file");
                  if (file)
                    location.assign(
                      "/api/personal/files/" + encodeURIComponent(file),
                    );
                }
              });
            }}
          >
            {pairing && challenge ? (
              <a
                className="primary"
                href={
                  "sms:" +
                  pairing.line +
                  "&body=" +
                  encodeURIComponent(pairing.message)
                }
              >
                Open Messages
              </a>
            ) : (
              <label>
                {challenge ? "Verification code" : "Phone number"}
                {challenge ? (
                  <input
                    value={code}
                    autoComplete="one-time-code"
                    inputMode="numeric"
                    pattern="[0-9]{4,10}"
                    onChange={(e) => setCode(e.target.value)}
                    required
                  />
                ) : (
                  <input
                    type="tel"
                    value={phone}
                    placeholder="+1 604 555 0100"
                    autoComplete="tel"
                    onChange={(e) =>
                      setPhone(e.target.value.replace(/[ ()-]/g, ""))
                    }
                    pattern="\+[1-9][0-9]{6,14}"
                    required
                  />
                )}
              </label>
            )}
            <button disabled={busy}>
              {challenge
                ? pairing
                  ? taskLink
                    ? "I sent it. Open my task"
                    : "I sent it — open my desk"
                  : taskLink
                    ? "Verify and open task"
                    : "Verify and open desk"
                : "Continue"}
            </button>
          </form>
          {challenge && (
            <button
              className="plain"
              onClick={() => {
                setPairing(undefined);
                setChallenge("");
                setCode("");
              }}
            >
              Use another number or request a new code
            </button>
          )}
        </section>
      ) : desk && referenceToken !== null ? (
        <ReferenceUpload key={referenceToken} token={referenceToken} line={desk.line} />
      ) : (
        desk && (
          <>
            <nav aria-label="Personal desk">
              {(desk.workspace === undefined ? ["errands", "settings"] : ["errands", "inbox", "workspace", "settings"]).map((t) => (
                <button
                  key={t}
                  aria-current={tab === t ? "page" : undefined}
                  onClick={() => {
                    setTab(t);
                    if (t === "settings" && (requestedConnection || instagramDraftId)) return;
                    setInstagramDraftId(null);
                    selectConnectionLink(null);
                    choose(0);
                  }}
                >
                  {t === "errands" ? "My errands" : t === "inbox" ? "Work inbox" : t === "workspace" ? "Workspace" : "Preferences & connections"}
                </button>
              ))}
            </nav>
            {tab === "inbox" && desk.workspace !== undefined ? (
              <WorkInbox paired={desk.workspace} openWorkspace={() => setTab("workspace")} />
            ) : tab === "workspace" && desk.workspace !== undefined ? (
              <section>
                <h1>Your workspace</h1>
                {desk.workspace ? (
                  <a className="button" href={workspaceUrl}>Open Kageha WebUI</a>
                ) : (
                  <form onSubmit={e => {
                    e.preventDefault();
                    void act(async () => {
                      await api("pair-workspace", { code: workspaceCode.trim() });
                      location.assign(workspaceUrl);
                    });
                  }}>
                    <p>Open Pair Kageha Workspace on your Mac. Enter its one-time code to use the full WebUI, including computer control and provider settings, on this device.</p>
                    <label>Workspace code
                      <input value={workspaceCode} onChange={e => setWorkspaceCode(e.target.value)}
                        required pattern="[a-fA-F0-9]{16}" maxLength={16} autoCapitalize="none" spellCheck={false} />
                    </label>
                    <button disabled={busy}>Pair and open workspace</button>
                  </form>
                )}
              </section>
            ) : tab === "errands" || tab === "workspace" ? (
              entry ? (
                <section>
                  <button className="plain" onClick={() => choose(0)}>
                    Back to my errands
                  </button>
                  <h1>{title(entry)}</h1>
                  <span className="status">{label(entry.state)}</span>
                  <p className="request">{entry.request}</p>
                  {entry.confirmation && (
                    <blockquote>{entry.confirmation}</blockquote>
                  )}
                  <h2>History</h2>
                  <ol className="history">
                    {events.map((e) => (
                      <li key={e.id}>
                        <time>
                          {new Date(e.at * 1000).toLocaleString(undefined, {
                            month: "short",
                            day: "numeric",
                            hour: "numeric",
                            minute: "2-digit",
                          })}
                        </time>
                        <div>
                          {e.note}
                          {e.source && <small>Source · {e.source}</small>}
                        </div>
                      </li>
                    ))}
                  </ol>
                  {entry.state !== "cancelled" &&
                    entry.state !== "reconciling" &&
                    entry.state !== "cancel_requested" && (
                      <>
                        <form
                          onSubmit={(e) => {
                            e.preventDefault();
                            void act(async () => {
                              await update({
                                op: "change",
                                errand: entry.id,
                                revision: entry.revision,
                                note,
                              });
                              setNote("");
                            });
                          }}
                        >
                          <label>
                            What should change?
                            <input
                              value={note}
                              onChange={(e) => setNote(e.target.value)}
                              required
                              maxLength={1000}
                            />
                          </label>
                          <button disabled={busy}>Request change</button>
                        </form>
                        <div className="actions">
                          {[
                            "paused",
                            "researching",
                            "amending",
                            "needs_decision",
                          ].includes(entry.state) && (
                            <button
                              className="secondary"
                              disabled={busy}
                              onClick={() =>
                                act(() =>
                                  update({
                                    op:
                                      entry.state === "paused"
                                        ? "resume"
                                        : "pause",
                                    errand: entry.id,
                                    revision: entry.revision,
                                  }),
                                )
                              }
                            >
                              {entry.state === "paused"
                                ? "Resume"
                                : "Pause work"}
                            </button>
                          )}
                          <button
                            className="secondary"
                            disabled={busy}
                            onClick={() =>
                              act(() =>
                                update({
                                  op: "cancel",
                                  errand: entry.id,
                                  revision: entry.revision,
                                }),
                              )
                            }
                          >
                            Request cancellation
                          </button>
                        </div>
                      </>
                    )}
                </section>
              ) : (
                <section>
                  <div className="spread">
                    <h1>My errands</h1>
                    <a className="button" href={messages}>
                      Open Messages
                    </a>
                  </div>
                  {!desk.errands.length ? (
                    <div className="empty">
                      <h2>What can I arrange for you?</h2>
                      <p>
                        Text me a dinner reservation or an appointment. You can
                        check its progress and change the details here.
                      </p>
                    </div>
                  ) : (
                    <ul className="entries">
                      {desk.errands.map((e) => (
                        <li key={e.id}>
                          <button onClick={() => choose(e.id)}>
                            <span className="status">{label(e.state)}</span>
                            <strong>{title(e)}</strong>
                            <span>{e.request}</span>
                          </button>
                        </li>
                      ))}
                    </ul>
                  )}
                  {!!desk.tasks?.length && (
                    <>
                      <h2>Recent assistant work</h2>
                      <ul className="entries">
                        {desk.tasks.map((task) => (
                          <li key={task.id}>
                            <strong>#{task.id} {task.objective}</strong>
                            <span>{label(task.state)}{task.verification ? " · " + label(task.verification) : ""}</span>
                            {task.progress && <p>{task.progress}</p>}
                          </li>
                        ))}
                      </ul>
                    </>
                  )}
                </section>
              )
            ) : (
              <section>
                <h1>Your preferences</h1>
                {desk.communication && (
                  <>
                    <h2>Communication defaults</h2>
                    {Object.entries(communicationOptions).map(([key, values]) => {
                      const setting = desk.communication?.find((item) => item.key === key);
                      return (
                        <div key={key}>
                          <label>
                            {communicationLabels[key as CommunicationKey]}
                            <select value={setting?.value || ""} disabled={busy}
                              onChange={(event) => {
                                const value = event.currentTarget.value;
                                void act(() => update(value ? {op:"communication_preference",preference:key,value}
                                  : {op:"forget_communication_preference",preference:key}));
                              }}>
                              <option value="">Use conversation context</option>
                              {values.map((value) => <option key={value} value={value}>{label(value)}</option>)}
                            </select>
                          </label>
                          {setting && <p>{setting.origin === "learned"
                            ? "Learned from tasks " + setting.source.ids?.map((id) => "#" + id).join(", ")
                            : setting.source.kind === "message" ? "Saved from your message" : "Saved in settings"}</p>}
                        </div>
                      );
                    })}
                  </>
                )}
                <h2>Remembered details</h2>
                <ul>
                  {desk.preferences.map((p) => (
                    <li className="spread" key={p.id}>
                      {p.value}
                      <button
                        className="plain"
                        disabled={busy}
                        onClick={() =>
                          act(() => update({ op: "forget", preference: p.id }))
                        }
                      >
                        Forget
                      </button>
                    </li>
                  ))}
                </ul>
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void act(async () => {
                      await update({ op: "remember", note: preferences });
                      setPreferences("");
                    });
                  }}
                >
                  <label>
                    Add a preference
                    <input
                      placeholder="I like a quiet table"
                      value={preferences}
                      maxLength={400}
                      onChange={(e) => setPreferences(e.target.value)}
                      required
                    />
                  </label>
                  <button disabled={busy}>Remember</button>
                </form>
                {capabilities && (
                  <>
                    <h2>Assistant capabilities</h2>
                    <label className="model-picker">
                      Conversation model
                      {capabilities.models.length > 0 && !capabilities.pinned ? (
                        <select
                          disabled={busy}
                          value={capabilities.models.includes(capabilities.current) ? capabilities.current : ""}
                          onChange={(e) => {
                            const model = e.currentTarget.value;
                            if (!model) return;
                            void act(async () => {
                              await ask({ op: "select_model", model });
                              setCapabilities({ ...capabilities, current: model });
                            });
                          }}
                        >
                          <option value="" disabled>Choose a ready model</option>
                          {capabilities.models.map((model) => <option key={model}>{model}</option>)}
                        </select>
                      ) : (
                        <small>{capabilities.current || "Ask the pilot operator to connect a model."}</small>
                      )}
                    </label>
                    <div className="row">
                      Image generation
                      <small>{capabilities.imageReady === null ? "Status unavailable" :
                        capabilities.imageReady ? "Provider configured" : "Ask the pilot operator to connect an image provider."}</small>
                    </div>
                  </>
                )}
                <h2>Connected accounts</h2>
                {connections.map((c) => {
                  if (c.kind === "extension") return (
                    <ZohoSettings key={c.name} ask={ask} unavailable={c.unavailable} open={requestedConnection === c.name} />
                  );
                  const metadataRecovery = c.name === "google-drive" && c.metadataRecovery === true;
                  const canCheck = Object.hasOwn(names,c.name) && !c.pairedWorkspace;
                  const requiresReconnect = c.needsReconnect || (canCheck && c.connected &&
                    (c.readAccess?.state === "reconnect" || c.readAccess?.state === "disconnected"));
                  return <div className="spread row" key={c.name} id={"connection-" + c.name}>
                    <div>
                      {c.label || names[c.name]}
                      <small aria-live={canCheck ? "polite" : undefined}>
                        {c.needsReconnect
                          ? "Reconnect required"
                          : c.connected
                          ? canCheck ? readAccessStatus(c) : "Connected"
                          : c.pending
                            ? "Waiting for Google"
                            : c.unavailable
                              ? "Unavailable"
                              : c.configured
                                ? "Ready to connect"
                                : "Setup required"}
                      </small>
                      {canCheck && c.readAccess?.state === "provider_disabled" && <small>
                        Ask the Google Cloud project administrator to enable this API, then choose Check access to verify the existing sign-in.
                      </small>}
                      {canCheck && c.calendarOutageRecovery && !c.readAccess && <small>
                        Check access to see whether this calendar is ready or needs to reconnect.
                      </small>}
                      {c.name === "google-drive" && c.configured && !c.pairedWorkspace && <small>
                        {c.accountEmail && <>{c.accountEmail} · </>}
                        {metadataRecovery ? "This saved request needs only file names and metadata." : <>
                          {c.contentAccess ? "File content access enabled." : "File lists and metadata."} Read-only file content access covers files this Google account can download.
                        </>}
                      </small>}
                      {c.name === "gmail" && c.accountEmail && !c.pairedWorkspace && <small>{c.accountEmail}</small>}
                      {c.pairedWorkspace && <small>{c.name === "google-drive"
                        ? metadataRecovery ? "Reconnect this Google Drive account in the paired workspace’s settings."
                          : "Use the paired workspace’s Google Drive settings to allow read-only file contents."
                        : `Reconnect this ${names[c.name]} account in the paired workspace’s settings.`}</small>}
                    </div>
                    <div>
                      {metadataRecovery && !c.pairedWorkspace && <button type="button" disabled={busy || !c.configured} className="secondary"
                        onClick={() => void act(() => connectAccount(c,"connect"))}>
                        {c.connected || requiresReconnect ? "Reconnect" : "Connect"}
                      </button>}
                      {!metadataRecovery && canCheck && (c.connected || c.calendarOutageRecovery) && c.configured && <button type="button" disabled={busy} className="secondary"
                        aria-label={`Check ${c.label || names[c.name]} access`}
                        onClick={() => void act(() => checkReadAccess(c))}>Check access</button>}
                      {!metadataRecovery && !c.calendarOutageRecovery && (!c.contentRecovery || requiresReconnect) && !c.pairedWorkspace && <button disabled={busy || !c.configured} className="secondary"
                        onClick={() => act(() => connectAccount(c,!c.connected || requiresReconnect ? "connect" : "disconnect",c.contentRecovery))}>
                        {requiresReconnect ? "Reconnect" : c.connected ? "Disconnect" : "Connect"}
                      </button>}
                      {c.name === "google-drive" && !metadataRecovery && c.configured && !c.pairedWorkspace && !(c.contentRecovery && c.contentAccess) &&
                        <button disabled={busy} className="secondary" onClick={() => act(() => connectAccount(c,"connect",!c.contentAccess))}>
                          {c.contentAccess ? "Switch to metadata only" : "Allow read-only file contents"}
                        </button>}
                      {c.pairedWorkspace && <a className="secondary" href={workspaceUrl}>Open workspace</a>}
                    </div>
                  </div>;
                })}
                {connectionRecovery && <button className="secondary" disabled={busy} onClick={() => act(async () => {
                  const navigation = connectionNavigation.current;
                  await ask({op:"resume_connection",connection:requestedConnection,recovery:connectionRecovery});
                  if (navigation === connectionNavigation.current) {
                    setConnectionNotice("Resume queued. Kageha will continue the saved request when this connection is ready.");
                  }
                })}>Resume this request</button>}
                {connectionNotice && <p role="status">{connectionNotice}</p>}
                <EmailCommandSettings request={emailCommands} personal workspaceUrl={workspaceUrl} />
                <InstagramSettings ask={ask} draftId={instagramDraftId} />
                <h2>Notifications</h2>
                <label className="check">
                  <input
                    type="checkbox"
                    checked={desk.monitoring}
                    disabled={busy}
                    onChange={(e) =>
                      act(() =>
                        update({ op: "monitor", enabled: e.target.checked }),
                      )
                    }
                  />
                  Include important mail and calendar changes in my daily digest and suggest new invitations to follow.
                </label>
                {desk.monitor_health?.filter(check => check.status !== "ready").map(check => (
                  <p key={check.source}>
                    {check.source === "gmail" ? "Gmail" : "Google Calendar"}{check.status === "connection"
                      ? " needs attention in Connections."
                      : " was unavailable at the last check."}
                  </p>
                ))}
                <label className="check">
                  <input
                    type="checkbox"
                    checked={desk.muted}
                    disabled={busy}
                    onChange={(e) =>
                      act(() => update({ op: "mute", muted: e.target.checked }))
                    }
                  />
                  Mute daily digests
                </label>
                {desk.quiet && (
                  <div className="quiet">
                    <p>Quiet hours for digests ({desk.timezone})</p>
                    {["From", "Until"].map((word, i) => (
                      <label key={word}>
                        {word}{" "}
                        <select
                          disabled={busy}
                          value={desk.quiet[i]}
                          onChange={(e) =>
                            act(() =>
                              update({
                                op: "quiet",
                                start:
                                  i === 0
                                    ? Number(e.target.value)
                                    : desk.quiet[0],
                                end:
                                  i === 1
                                    ? Number(e.target.value)
                                    : desk.quiet[1],
                              }),
                            )
                          }
                        >
                          {Array.from({ length: 24 }, (_, h) => (
                            <option key={h} value={h}>
                              {String(h).padStart(2, "0")}:00
                            </option>
                          ))}
                        </select>
                      </label>
                    ))}
                  </div>
                )}
                <h2>Account</h2>
                {deleting ? (
                  <form
                    onSubmit={(e) => {
                      e.preventDefault();
                      void act(async () => {
                        await ask({
                          op: "request_deletion",
                          confirm: confirmation,
                        });
                        setDeleted(true);
                      });
                    }}
                  >
                    <label>
                      Type DELETE to suspend your assistant and request deletion
                      of its data
                      <input
                        value={confirmation}
                        onChange={(e) => setConfirmation(e.target.value)}
                        required
                        pattern="DELETE"
                      />
                    </label>
                    <div className="actions">
                      <button disabled={busy || confirmation !== "DELETE"}>
                        Request deletion
                      </button>
                      <button
                        type="button"
                        className="secondary"
                        onClick={() => setDeleting(false)}
                      >
                        Keep my account
                      </button>
                    </div>
                  </form>
                ) : (
                  <button className="plain" onClick={() => setDeleting(true)}>
                    Delete my account
                  </button>
                )}
              </section>
            )}
          </>
        )
      )}
    </main>
  );
}
const root = document.getElementById("root");
if (root) createRoot(root).render(<App />);

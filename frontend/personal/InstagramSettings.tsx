import { useEffect, useRef, useState } from "react";

type Draft = {
  id: string;
  version: string;
  caption: string;
  photos: string[];
  state: string;
  managed: boolean;
  permalink?: string;
  detail?: string;
};
const inProgress = (state: string) => ["queued", "publishing", "checking"].includes(state);
type Instagram = {
  configured: boolean;
  connected: boolean;
  username?: string;
  appId?: string;
  configId?: string;
  callback: string;
  canPublish: boolean;
  drafts: Draft[];
};
type Desk = <T>(value: object) => Promise<T>;
export const instagramOAuthState = "personal-oauth-instagram";
export const instagramOAuthDraft = "personal-oauth-instagram-draft";

export function InstagramSettings({ ask, draftId }: { ask: Desk; draftId?: string | null }) {
  const section = useRef<HTMLDivElement>(null);
  const [value, setValue] = useState<Instagram>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [appId, setAppId] = useState("");
  const [configId, setConfigId] = useState("");
  const [secret, setSecret] = useState("");
  const [version, setVersion] = useState("v27.0");
  const [username, setUsername] = useState("");
  const [caption, setCaption] = useState("");
  const [images, setImages] = useState("");
  const [edit, setEdit] = useState<{id: string; text: string}>();
  useEffect(() => {
    void ask<Instagram>({op:"instagram_status"}).then(setValue).catch(error => setError(error.message));
  }, [ask]);

  const loaded = !!value;
  useEffect(() => {
    if (draftId && loaded) section.current?.scrollIntoView?.({block:"start"});
  }, [draftId, loaded]);

  const pending = value?.drafts.some(draft => inProgress(draft.state));
  useEffect(() => {
    if (!pending) return;
    const timer = window.setInterval(() => {
      void ask<Instagram>({op:"instagram_status"}).then(setValue).catch(() => {});
    }, 4000);
    return () => window.clearInterval(timer);
  }, [ask,pending]);

  async function run(operation: () => Promise<void>) {
    setError("");
    setBusy(true);
    try { await operation(); }
    catch (e) { setError(e instanceof Error ? e.message : "Instagram is unavailable."); }
    finally { setBusy(false); }
  }
  async function update(payload: object) { setValue(await ask<Instagram>(payload)); }
  async function connect() {
    const session = await ask<{url:string,state:string}>({op:"instagram_connect"});
    const url = new URL(session.url);
    if (url.origin !== "https://www.facebook.com" || url.pathname !== "/dialog/oauth" ||
        !session.state || url.searchParams.get("state") !== session.state) throw Error("Invalid Meta sign-in address.");
    sessionStorage.setItem(instagramOAuthState, session.state);
    if (draftId) sessionStorage.setItem(instagramOAuthDraft, draftId);
    else sessionStorage.removeItem(instagramOAuthDraft);
    location.assign(url);
  }
  return (
    <div className="row instagram-settings" ref={section}>
      <div className="spread">
        <div>Instagram
          <small>{value?.connected ? "@" + value.username : value?.configured ? "Ready to connect" : "Setup required"}</small>
        </div>
        {value?.configured && <button className="secondary" disabled={busy}
          onClick={() => void run(value.connected ? () => update({op:"instagram_disconnect"}) : connect)}>
          {value.connected ? "Disconnect" : "Connect with Meta"}
        </button>}
      </div>
      {error && <p role="alert">{error}</p>}
      {value && !value.connected && <details open={!value.configured}>
        <summary>Meta app setup</summary>
        <form onSubmit={event => {
          event.preventDefault();
          void run(async () => {
            await update({op:"instagram_setup",appId:appId || value.appId,configId:configId || value.configId,appSecret:secret,version,username});
            setSecret("");
          });
        }}>
          <small>Register this redirect URL in Meta. <code>{value.callback}</code></small>
          <label>Meta app ID<input required inputMode="numeric" value={appId || value.appId || ""} onChange={e=>setAppId(e.target.value)} /></label>
          <label>Unified Login configuration ID<input required inputMode="numeric" value={configId || value.configId || ""} onChange={e=>setConfigId(e.target.value)} /></label>
          <label>Meta app secret<input required type="password" autoComplete="new-password" value={secret} onChange={e=>setSecret(e.target.value)} /></label>
          <label>Graph API version<input required value={version} onChange={e=>setVersion(e.target.value)} /></label>
          <label>Instagram username <small>Optional when Meta shares one account</small><input value={username} onChange={e=>setUsername(e.target.value)} /></label>
          <button disabled={busy}>Save Instagram setup</button>
        </form>
      </details>}
      {value?.connected && <details open={draftId ? true : undefined}>
        <summary>Instagram drafts</summary>
        {!draftId && <form onSubmit={event => {
          event.preventDefault();
          void run(async () => {
            await update({op:"instagram_draft",caption,photos:images.split("\n").map(s=>s.trim()).filter(Boolean)});
            setCaption("");
            setImages("");
          });
        }}>
          <label>Caption<textarea value={caption} onChange={e=>setCaption(e.target.value)} maxLength={2200} /></label>
          <label>Public JPEG URLs <small>One URL per line, in carousel order</small>
            <textarea required value={images} onChange={e=>setImages(e.target.value)} />
          </label>
          <button disabled={busy}>Save draft</button>
        </form>}
        {!value.canPublish && <small>Publishing permission is required before a draft can go live.</small>}
        {draftId && !value.drafts.some(draft => draft.id === draftId) && <p>This draft is unavailable.</p>}
        {value.drafts.filter(draft => !draftId || draft.id === draftId).map(draft => <article className="row" key={draft.id}>
          <h3>{draft.photos.length === 1 ? "Photo post" : draft.photos.length + "-slide carousel"} for @{value.username}</h3>
          <ol className="instagram-photos">{draft.photos.map((url,i)=><li key={i}>
            {draft.managed
              ? <a href={url} target="_blank" rel="noreferrer"><img src={url} alt={"Slide " + (i+1)} loading="lazy" /></a>
              : <a href={url} target="_blank" rel="noreferrer">Preview photo {i+1}</a>}
          </li>)}</ol>
          {edit?.id === draft.id ? <form onSubmit={event => {
            event.preventDefault();
            void run(async () => {
              await update({op:"instagram_edit",id:draft.id,version:draft.version,caption:edit.text});
              setEdit(undefined);
            });
          }}>
            <label>Caption<textarea value={edit.text} maxLength={2200} onChange={event=>setEdit({id:draft.id,text:event.target.value})} /></label>
            <button disabled={busy}>Save caption</button>
            <button className="plain" type="button" onClick={()=>setEdit(undefined)}>Cancel edit</button>
          </form> : <p className="instagram-caption">{draft.caption || "No caption"}</p>}
          {draft.permalink ? <a href={draft.permalink} target="_blank" rel="noreferrer">View published post</a>
            : draft.state === "published" ? <small>Instagram returned a publish receipt.</small>
            : inProgress(draft.state) ? <small role="status">{draft.detail || "Publishing to Instagram…"}</small>
            : draft.state === "uncertain" ? <small>{draft.detail || "Check the Instagram account for this draft before trying again."}</small>
            : draft.state === "failed" ? <div>
                <p>{draft.detail}</p>
                <button disabled={busy} onClick={()=>void run(()=>update({op:"instagram_retry",id:draft.id}))}>Review again</button>
              </div>
            : edit?.id !== draft.id && <div className="spread">
                <button disabled={busy || !value.canPublish}
                  onClick={()=>void run(()=>update({op:"instagram_publish",id:draft.id,version:draft.version,approve:true}))}>Publish to Instagram</button>
                {draft.state === "draft" && <button className="plain" disabled={busy} onClick={()=>setEdit({id:draft.id,text:draft.caption})}>Edit caption</button>}
                <button className="plain" disabled={busy} onClick={()=>void run(()=>update({op:"instagram_discard",id:draft.id}))}>Discard draft</button>
              </div>}
        </article>)}
      </details>}
    </div>
  );
}

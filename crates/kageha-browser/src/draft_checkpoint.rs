//! Crash recovery for text entered into the dedicated private browser. This
//! module only reads documents and exposes a local copy for manual recovery.
use crate::{browser, cdp::Cdp, private_profile::PrivateProfile, state};
use chacha20poly1305::{
    aead::{Aead, AeadCore, OsRng, Payload},
    KeyInit, XChaCha20Poly1305, XNonce,
};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use zeroize::Zeroizing;

const KEY: &str = "drafts.key";
const DATA: &str = "drafts.sealed";
const AAD: &[u8] = b"kageha-private-browser-drafts-v1";
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_DRAFTS: usize = 32;

pub(crate) fn protects(profile: &PrivateProfile) -> bool {
    !matches!(profile.state_path().join(DATA).symlink_metadata(),
        Err(error) if error.kind() == io::ErrorKind::NotFound)
}

const FIELDS: &str = r#"(() => {
    const hidden = /(password|passwd|passcode|secret|token|verification|otp|one.time|pin\b|security code|credit.card|card.number|cvv|cvc|routing.number|social.security)/i;
    if (document.querySelector('input[type=password],[autocomplete=one-time-code]') || /(?:^|\/)(?:login|signin|sign-in|oauth|oauth2|password-reset)(?:\/|$)/i.test(location.pathname)) return [];
    const seen = [];
    for (const field of document.querySelectorAll('input,textarea,select,[contenteditable=true],[contenteditable=""],[contenteditable=plaintext-only]')) {
        if (seen.length >= 20) break;
        if (field.disabled || field.readOnly || field.closest('[inert]') || !field.checkVisibility({opacityProperty:true,visibilityProperty:true})) continue;
        const type = field instanceof HTMLInputElement ? field.type : field.localName;
        if (!['text','email','url','tel','number','checkbox','radio','textarea','select','div','p','span','section'].includes(type)) continue;
        if (field.hasAttribute('autocomplete') && /(^|\s)(cc-|current-password|new-password|one-time-code|off\b)/i.test(field.autocomplete)) continue;
        const label = field.getAttribute('aria-label') || Array.from(field.labels || []).map(x => x.innerText).join(' ')
            || field.name || field.id || field.getAttribute('placeholder') || 'Editable text';
        if (hidden.test(label+' '+field.id+' '+(field.name||'')+' '+(field.autocomplete||''))) continue;
        const toggle = ['checkbox','radio'].includes(type);
        if (toggle && (field.indeterminate || field.checked === field.defaultChecked)) continue;
        if (type === 'select' && Array.from(field.options).every(option => option.selected === option.defaultSelected)) continue;
        const raw = toggle ? (field.checked ? 'Checked' : 'Unchecked')
            : type === 'select' ? Array.from(field.selectedOptions).map(option => option.text).join(', ')
            : field.isContentEditable ? field.innerText : field.value;
        if (!raw || !raw.trim() || raw === field.defaultValue) continue;
        const value = raw.slice(0, 2048);
        const numbers = value.replace(/[^0-9]/g,'');
        if ((numbers.length >= 13 && numbers.length <= 19 && /^[\d -]+$/.test(value.trim())) ||
            /\b(?:Bearer |sk-[A-Za-z0-9]|ghp_[A-Za-z0-9]|AKIA[A-Z0-9])/.test(value)) continue;
        seen.push({label:label.trim().slice(0,160),value,truncated:raw.length>value.length});
    }
    return seen;
})()"#;

fn crypto(profile: &PrivateProfile, create: bool) -> io::Result<XChaCha20Poly1305> {
    let path = profile.state_path().join(KEY);
    if create && !path.exists() {
        let key = Zeroizing::new(XChaCha20Poly1305::generate_key(&mut OsRng).to_vec());
        match OpenOptions::new()
            .write(true)
            .mode(0o600)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(&key)?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
    }
    let key = Zeroizing::new(state::read_private(&path, 32)?);
    XChaCha20Poly1305::new_from_slice(&key).map_err(io::Error::other)
}

pub(crate) fn read(profile: &PrivateProfile) -> io::Result<Vec<Value>> {
    let data = match state::read_private(&profile.state_path().join(DATA), MAX_BYTES) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if data.len() < 40 {
        return Err(io::Error::other("invalid encrypted draft checkpoint"));
    }
    let (nonce, sealed) = data.split_at(24);
    let clear = Zeroizing::new(
        crypto(profile, false)?
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: sealed,
                    aad: AAD,
                },
            )
            .map_err(|_| io::Error::other("draft checkpoint authentication failed"))?,
    );
    serde_json::from_slice(&clear).map_err(io::Error::other)
}

fn save(profile: &PrivateProfile, drafts: &[Value]) -> io::Result<()> {
    let clear = Zeroizing::new(serde_json::to_vec(drafts)?);
    if clear.len() as u64 > MAX_BYTES - 40 {
        return Err(io::Error::other("draft checkpoint too large"));
    }
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let sealed = crypto(profile, true)?
        .encrypt(
            &nonce,
            Payload {
                msg: &clear,
                aad: AAD,
            },
        )
        .map_err(|_| io::Error::other("draft checkpoint encryption failed"))?;
    let mut data = nonce.to_vec();
    data.extend(sealed);
    state::replace_private(profile.state_path(), DATA, &data)
}

async fn inspect(cdp: &mut Cdp, id: &str) -> crate::cdp::Result<Value> {
    let session = cdp.attach(id).await?;
    let result =
        async {
            let tree = cdp
                .call(Some(&session), "Page.getFrameTree", json!({}))
                .await?;
            let frame = &tree["frameTree"]["frame"];
            let frame_id = frame["id"].as_str().ok_or("document_changed")?;
            let start_url = frame["url"].as_str().ok_or("document_changed")?;
            let url = url::Url::parse(start_url).map_err(|_| "unsupported_page_url")?;
            if !matches!(url.scheme(), "https" | "http")
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Ok(Value::Null);
            }
            let world = cdp
                .call(
                    Some(&session),
                    "Page.createIsolatedWorld",
                    json!({"frameId":frame_id,"worldName":"kageha-draft-read"}),
                )
                .await?;
            let fields = cdp.call(Some(&session), "Runtime.evaluate", json!({
            "contextId":world["executionContextId"],"expression":FIELDS,"returnByValue":true
        })).await?;
            let latest = cdp
                .call(Some(&session), "Page.getFrameTree", json!({}))
                .await?;
            if latest["frameTree"]["frame"]["loaderId"] != frame["loaderId"]
                || latest["frameTree"]["frame"]["url"] != frame["url"]
            {
                return Ok(Value::Null);
            }
            Ok(
                json!({"page":format!("{}{}",url.origin().ascii_serialization(),url.path()),
            "tab_id":id,"fields":fields["result"]["value"]}),
            )
        }
        .await;
    let _ = cdp.detach(&session).await;
    result
}

pub(crate) async fn checkpoint(profile: &PrivateProfile) -> io::Result<()> {
    let Some(session) = profile.load()? else {
        return Ok(());
    };
    if !session.active
        || session.selected.is_empty()
        || !session.targets.contains(&session.selected)
    {
        return Ok(());
    }
    let endpoint = profile.endpoint()?;
    let Some((port, path)) = browser::endpoint(&endpoint) else {
        return Ok(());
    };
    if path != session.debugger_path {
        return Ok(());
    }
    let mut cdp = Cdp::connect(port, &path, true)
        .await
        .map_err(io::Error::other)?;
    let mut draft = inspect(&mut cdp, &session.selected)
        .await
        .map_err(io::Error::other)?;
    if !draft["fields"].as_array().is_some_and(|v| !v.is_empty()) {
        return Ok(());
    }
    let mut drafts = read(profile)?;
    let same_page = |old: &Value| old["tab_id"] == draft["tab_id"] && old["page"] == draft["page"];
    if drafts
        .iter()
        .find(|old| same_page(old))
        .is_some_and(|old| old["fields"] == draft["fields"])
    {
        return Ok(());
    }
    drafts.retain(|old| !same_page(old));
    draft["saved_at_ms"] = json!(crate::protocol::now_ms());
    drafts.insert(0, draft);
    drafts.truncate(MAX_DRAFTS);
    while serde_json::to_vec(&drafts)?.len() > (MAX_BYTES - 40) as usize {
        drafts.pop();
    }
    save(profile, &drafts)
}

use crate::cdp::{field, Cdp, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

pub(crate) const CANDIDATES: &str = "private_idle_candidates";
pub(crate) const RECOVER: &str = "recover_private_capacity";
pub(crate) const SUSPEND: &str = "suspend_idle_private";
pub(crate) const VIEW: &str = "note_private_browser_view";
pub(crate) const LOCAL_METHODS: &[&str] = &[CANDIDATES, RECOVER, SUSPEND, VIEW];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    pub workspace_id: String,
    pub browser_id: String,
}

impl Candidate {
    pub(crate) fn valid_for(&self, workspace: &str) -> bool {
        let max = crate::protocol::limit("id_bytes");
        self.workspace_id != workspace && !self.workspace_id.is_empty()
            && self.workspace_id.len() <= max && !self.workspace_id.chars().any(char::is_control)
            && !self.browser_id.is_empty() && self.browser_id.len() <= max
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recovery {
    pub binding_id: String,
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Page {
    id: String,
    url: String,
}

impl Page {
    pub(crate) fn blank(&self) -> bool {
        matches!(self.url.as_str(), "about:blank" | "chrome://newtab/")
    }

    pub(crate) fn fingerprint(&self) -> String {
        fingerprint(&self.url)
    }

    pub(crate) fn restorable(&self, managed_targets: &[String]) -> bool {
        !self.blank() || managed_targets.contains(&self.id)
    }
}

pub(crate) fn fingerprint(url: &str) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(url.as_bytes()))
}

pub(crate) async fn pages(cdp: &mut Cdp) -> Result<Vec<Page>> {
    let reply = cdp.call(None, "Target.getTargets", json!({})).await?;
    let targets = reply["targetInfos"].as_array().ok_or("cdp_invalid_reply")?;
    let mut pages = Vec::new();
    for target in targets {
        let kind = field(target, "type")?;
        let url = field(target, "url")?;
        match kind {
            "page" if target["subtype"].is_null() => {
                pages.push(Page {
                    id: field(target, "targetId")?.into(),
                    url: url.into(),
                });
            }
            // Frames are checked in their parent document. Unknown targets
            // may hold work that native browser restore cannot recover.
            "iframe" | "worker" | "shared_worker" | "service_worker" => (),
            "browser_ui" if url == "chrome://omnibox-popup.top-chrome/" => (),
            _ => return Err("private_browser_target_unverified"),
        }
    }
    pages.sort();
    if pages.len() > 32 {
        return Err("private_browser_target_unverified");
    }
    Ok(pages)
}

// Inspect in an isolated world and return only a boolean. Cross-origin
// documents, opaque editors, and changes to native form values are blockers.
const CLEAN_DOCUMENT: &str = r#"(() => {
    let budget = 20000;
    function clean(doc) {
        if (!doc || doc.readyState !== "complete" || !doc.documentElement ||
            doc.designMode.toLowerCase() === "on" || doc.defaultView.onbeforeunload) return false;
        return scan(doc);
    }
    function scan(root) {
        for (const element of root.querySelectorAll("*")) {
            if (--budget < 0) return false;
            if (element.isContentEditable || element.matches(
                '[role=textbox],[role=combobox],[role=spinbutton],[role=slider],dialog[open],object,embed'
            )) return false;
            switch (element.localName) {
                case "input":
                    if (element.type === "file") return false;
                    if (element.type === "checkbox" || element.type === "radio") {
                        if (element.checked !== element.defaultChecked || element.indeterminate) return false;
                    } else if (element.value !== element.defaultValue) return false;
                    break;
                case "textarea":
                    if (element.value !== element.defaultValue) return false;
                    break;
                case "select": {
                    const options = Array.from(element.options);
                    const explicit = options.filter(option => option.defaultSelected);
                    const baseline = element.multiple ? explicit : explicit.length ? explicit.slice(-1)
                        : element.size <= 1 ? options.filter(option => !option.matches(":disabled")).slice(0, 1) : [];
                    if (options.some(option => option.selected !== baseline.includes(option))) return false;
                    break;
                }
                case "iframe":
                case "frame":
                    if (!clean(element.contentDocument)) return false;
                    break;
            }
            if (element.shadowRoot && !scan(element.shadowRoot)) return false;
        }
        return true;
    }
    return clean(document);
})()"#;

fn has_closed_shadow(node: &serde_json::Value) -> bool {
    ["children", "shadowRoots"].into_iter().any(|key| {
        node[key]
            .as_array()
            .into_iter()
            .flatten()
            .any(|child| child["shadowRootType"] == "closed" || has_closed_shadow(child))
    }) || node.get("contentDocument").is_some_and(has_closed_shadow)
}

async fn clean_page(cdp: &mut Cdp, page: &Page) -> Result<bool> {
    if !page.blank() {
        cdp.check_url(&page.url)?;
    }
    let session = cdp.attach(&page.id).await?;
    let result = async {
        let before = cdp
            .call(Some(&session), "Page.getFrameTree", json!({}))
            .await?;
        let top = &before["frameTree"]["frame"];
        let frame = field(top, "id")?;
        field(top, "loaderId")?;
        let world = cdp
            .call(
                Some(&session),
                "Page.createIsolatedWorld",
                json!({"frameId":frame,"worldName":"kageha-idle-check"}),
            )
            .await?;
        let context = world["executionContextId"]
            .as_u64()
            .ok_or("cdp_invalid_reply")?;
        let inspected = cdp.call(Some(&session), "Runtime.evaluate", json!({
            "expression":CLEAN_DOCUMENT,"contextId":context,"returnByValue":true,"timeout":200,
        })).await?;
        if inspected["result"]["value"] != true {
            return Ok(false);
        }
        let dom = cdp
            .call(
                Some(&session),
                "DOM.getDocument",
                json!({"depth":-1,"pierce":true}),
            )
            .await?;
        if dom["root"]["nodeType"] != 9 || has_closed_shadow(&dom["root"]) {
            return Ok(false);
        }
        let after = cdp
            .call(Some(&session), "Page.getFrameTree", json!({}))
            .await?;
        Ok(before == after)
    }
    .await;
    cdp.detach(&session).await?;
    result
}

pub(crate) async fn safe_to_suspend(cdp: &mut Cdp, current: &[Page]) -> Result<bool> {
    for page in current {
        if !clean_page(cdp, page).await? {
            return Ok(false);
        }
    }
    Ok(pages(cdp).await? == current)
}

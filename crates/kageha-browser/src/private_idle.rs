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
    pub(crate) fn fingerprint(&self) -> String {
        fingerprint(&self.url)
    }

    pub(crate) fn restorable(&self, managed_targets: &[String]) -> bool {
        !matches!(self.url.as_str(), "about:blank" | "chrome://newtab/") || managed_targets.contains(&self.id)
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
        if target["type"] == "page" && target["subtype"].is_null() {
            pages.push(Page {
                id: field(target, "targetId")?.into(),
                url: field(target, "url")?.into(),
            });
        }
    }
    pages.sort();
    Ok(pages)
}

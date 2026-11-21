//! Confirm outbound Gmail messages using the original mailbox and delivery evidence.
use super::message;
use crate::{gmail_send::SendReceipt, native_auth, ui_store::ApiResult, webui::Database};
use serde_json::Value;

pub(super) struct SentMessage {
    pub(super) receipt: SendReceipt,
    pub(super) header: String,
}

fn read_metadata(
    proof: &Value,
    provider: &str,
    expected_thread: Option<&str>,
) -> Option<SentMessage> {
    let receipt = SendReceipt::confirmed(proof, expected_thread)?;
    if receipt.message_id != provider
        || !proof["labelIds"]
            .as_array()?
            .iter()
            .any(|label| label == "SENT")
    {
        return None;
    }
    let header = message::header(&proof["payload"], "Message-ID")
        .ok()
        .flatten()
        .filter(|id| message::message_id(id))?;
    Some(SentMessage {
        receipt,
        header: header.to_owned(),
    })
}

pub(super) fn metadata(
    db: &Database,
    account: &str,
    authority: &str,
    provider: &str,
    expected_thread: Option<&str>,
) -> ApiResult<Option<SentMessage>> {
    if !message::provider_id(provider) {
        return Ok(None);
    }
    let proof = native_auth::gmail_channel_get(
        db,
        account,
        authority,
        &format!("messages/{provider}"),
        &[("format", "metadata"), ("metadataHeaders", "Message-ID")],
    )?;
    Ok(read_metadata(&proof, provider, expected_thread))
}

pub(super) fn find_by_header(
    db: &Database,
    account: &str,
    authority: &str,
    rfc_id: &str,
    expected_thread: Option<&str>,
) -> ApiResult<Option<SendReceipt>> {
    if !message::message_id(rfc_id) {
        return Ok(None);
    }
    let search = format!("rfc822msgid:{rfc_id}");
    let listing = native_auth::gmail_channel_get(
        db,
        account,
        authority,
        "messages",
        &[("labelIds", "SENT"), ("q", &search), ("maxResults", "2")],
    )?;
    let Some([item]) = listing["messages"].as_array().map(Vec::as_slice) else {
        return Ok(None);
    };
    if !listing["nextPageToken"].is_null() {
        return Ok(None);
    }
    let Some(receipt) = SendReceipt::confirmed(item, expected_thread) else {
        return Ok(None);
    };
    let confirmed = metadata(
        db,
        account,
        authority,
        &receipt.message_id,
        Some(&receipt.thread_id),
    )?;
    Ok(confirmed
        .filter(|proof| proof.header == rfc_id)
        .map(|proof| proof.receipt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checks_sent_message_identity_thread_and_header() {
        let valid = json!({"id":"expected", "threadId":"original", "labelIds":["SENT"],
            "payload":{"headers":[{"name":"Message-ID","value":"<verified@example.test>"}]}});
        assert_eq!(
            read_metadata(&valid, "expected", Some("original"))
                .unwrap()
                .header,
            "<verified@example.test>"
        );
        assert!(read_metadata(&valid, "another-id", Some("original")).is_none());
        assert!(read_metadata(&valid, "expected", Some("another-thread")).is_none());
        let mut inbox_copy = valid;
        inbox_copy["labelIds"] = json!(["INBOX"]);
        assert!(read_metadata(&inbox_copy, "expected", Some("original")).is_none());
    }
}

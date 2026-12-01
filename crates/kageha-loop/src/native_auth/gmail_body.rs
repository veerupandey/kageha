//! Turn Gmail's inline MIME payloads into bounded, readable source text.
use ego_tree::iter::Edge;
use scraper::{node::Element, Html};
use serde_json::{json, Value};

const MESSAGE_CHARS: usize = 6000;
const THREAD_CHARS: usize = 24000;
const DECODE_BYTES: usize = 128 * 1024;

pub(crate) fn add_message_text(message: &mut Value) {
    let mut remaining = MESSAGE_CHARS;
    add_text(message, &mut remaining);
}

pub(crate) fn add_thread_text(thread: &mut Value) {
    let Some(messages) = thread["messages"].as_array_mut() else {
        return;
    };
    // Gmail returns messages in thread order. Give the latest updates the text budget
    // first without reordering the provider's messages or changing their IDs.
    let mut remaining = THREAD_CHARS;
    for message in messages.iter_mut().rev() {
        add_text(message, &mut remaining);
    }
}

fn add_text(message: &mut Value, remaining: &mut usize) {
    if !message["payload"].is_object() {
        return;
    }
    if *remaining == 0 {
        message["body_text_truncated"] = json!(true);
        return;
    }
    let Some((body, source_truncated)) = mime_text(&message["payload"]) else {
        return;
    };
    let limit = (*remaining).min(MESSAGE_CHARS);
    let end = body
        .char_indices()
        .nth(limit)
        .map_or(body.len(), |(offset, _)| offset);
    message["body_text"] = json!(&body[..end]);
    message["body_text_truncated"] = json!(source_truncated || end < body.len());
    *remaining -= body[..end].chars().count();
}

fn content_type(part: &Value) -> Option<&str> {
    part["headers"].as_array()?.iter().find_map(|header| {
        header["name"]
            .as_str()?
            .eq_ignore_ascii_case("Content-Type")
            .then(|| header["value"].as_str())
            .flatten()
    })
}

fn mime_name(part: &Value) -> &str {
    part["mimeType"]
        .as_str()
        .or_else(|| content_type(part))
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .unwrap_or_else(|| {
            if part["parts"].is_array() {
                "multipart/mixed"
            } else {
                "text/plain"
            }
        })
}

fn mime_text(part: &Value) -> Option<(String, bool)> {
    if super::gmail_is_attachment(part) {
        return None;
    }
    let kind = mime_name(part).to_ascii_lowercase();
    if let Some(children) = part["parts"].as_array() {
        if kind == "multipart/alternative" {
            return children
                .iter()
                .filter(|child| mime_name(child).eq_ignore_ascii_case("text/plain"))
                .find_map(mime_text)
                .or_else(|| children.iter().rev().find_map(mime_text));
        }
        if !kind.starts_with("multipart/") {
            return None;
        }
        let mut text = String::new();
        let mut truncated = false;
        for (body, part_truncated) in children.iter().filter_map(mime_text) {
            if text.len() >= DECODE_BYTES {
                truncated = true;
                break;
            }
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&body);
            truncated |= part_truncated;
        }
        return (!text.is_empty()).then_some((text, truncated));
    }
    match kind.as_str() {
        "text/plain" => inline_text(part, false),
        "text/html" => inline_text(part, true),
        _ => None,
    }
}

fn inline_text(part: &Value, html: bool) -> Option<(String, bool)> {
    let encoded = part["body"]["data"].as_str()?.as_bytes();
    let limit = DECODE_BYTES / 3 * 4;
    let truncated = encoded.len() > limit;
    let encoded = &encoded[..encoded.len().min(limit)];
    let decoded = if encoded.ends_with(b"=") {
        data_encoding::BASE64URL.decode(encoded)
    } else {
        data_encoding::BASE64URL_NOPAD.decode(encoded)
    }
    .ok()?;
    let encoding = content_type(part)
        .into_iter()
        .flat_map(|header| header.split(';').skip(1))
        .filter_map(|parameter| parameter.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("charset"))
        .and_then(|(_, value)| {
            encoding_rs::Encoding::for_label(value.trim().trim_matches(['"', '\'']).as_bytes())
        })
        .unwrap_or(encoding_rs::UTF_8);
    let (decoded, _, _) = encoding.decode(&decoded);
    let text = if html {
        html_text(&decoded)
    } else {
        decoded.trim().to_owned()
    };
    (!text.is_empty()).then_some((text, truncated))
}

fn suppressed(element: &Element) -> bool {
    matches!(
        element.name(),
        "head" | "script" | "style" | "template" | "noscript"
    ) || element.attr("hidden").is_some()
        || element.attr("style").is_some_and(|style| {
            style
                .split(';')
                .filter_map(|declaration| declaration.split_once(':'))
                .any(|(key, value)| {
                    let key = key.trim().to_ascii_lowercase();
                    let value = value
                        .split('!')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    matches!(
                        (key.as_str(), value.as_str()),
                        ("display", "none") | ("visibility", "hidden")
                    )
                })
        })
}

fn html_text(html: &str) -> String {
    visible_html(html, false, ' ').split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn command_text_from_html(html: &str) -> String {
    visible_html(html, true, '\n')
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn report_text_from_html(html: &str) -> String {
    visible_html(html, false, '\n')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn quoted_history(element: &Element) -> bool {
    element.name() == "blockquote"
        || element.classes().any(|class| matches!(
            class, "gmail_quote" | "gmail_quote_container" | "yahoo_quoted"
                | "protonmail_quote" | "moz-cite-prefix"
        ))
        || element.id().is_some_and(|id| id.eq_ignore_ascii_case("divRplyFwdMsg"))
}

fn visible_html(html: &str, stop_at_quote: bool, boundary: char) -> String {
    let document = Html::parse_document(html);
    let separator = |element: &Element| {
        matches!(
            element.name(),
            "br" | "p"
                | "div"
                | "li"
                | "td"
                | "th"
                | "tr"
                | "hr"
                | "blockquote"
                | "section"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        )
    };
    let mut hidden_depth = 0;
    let mut text = String::new();
    for edge in document.root_element().traverse() {
        match edge {
            Edge::Open(node) => {
                if node.value().as_element().is_some_and(suppressed) {
                    hidden_depth += 1;
                } else if hidden_depth == 0 {
                    if stop_at_quote && node.value().as_element().is_some_and(quoted_history) {
                        // The plain-body parser also removes a visible attribution
                        // directly above this quote boundary.
                        text.push_str("\n>");
                        break;
                    } else if let Some(value) = node.value().as_text() {
                        if stop_at_quote {
                            text.extend(value.chars().map(|c| {
                                if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c }
                            }));
                        } else {
                            text.push_str(value);
                        }
                    } else if node.value().as_element().is_some_and(separator) {
                        text.push(boundary);
                    }
                }
            }
            Edge::Close(node) => {
                if node.value().as_element().is_some_and(suppressed) {
                    hidden_depth -= 1;
                } else if hidden_depth == 0 && node.value().as_element().is_some_and(separator) {
                    text.push(boundary);
                }
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_encoding::BASE64URL_NOPAD;

    fn leaf(kind: &str, text: &[u8]) -> Value {
        json!({"mimeType":kind,"body":{"data":BASE64URL_NOPAD.encode(text)}})
    }

    #[test]
    fn plain_alternative_wins_and_attached_messages_are_not_body_text() {
        let mut plain = leaf("text/plain", b"Total: 72. Caf\xe9.");
        plain["headers"] =
            json!([{"name":"Content-Type","value":"text/plain; charset=windows-1252"}]);
        let attachment = json!({"mimeType":"multipart/mixed","filename":"attached.eml","parts":
            [leaf("text/plain", b"Unrelated total: 99.")]});
        let payload = json!({"mimeType":"multipart/mixed","parts":[
            {"mimeType":"multipart/alternative","parts":[plain,leaf("text/html", b"<p>Duplicate amount.</p>")]},
            attachment
        ]});
        let mut message = json!({"id":"message-1","snippet":"Provider preview","payload":payload});
        add_message_text(&mut message);
        assert_eq!(message["body_text"], "Total: 72. Café.");
        assert_eq!(message["body_text_truncated"], false);
        assert_eq!(message["payload"], payload);
        assert_eq!(message["snippet"], "Provider preview");
    }

    #[test]
    fn html_only_invoice_excludes_script_and_hidden_text() {
        let html = b"<div style='display:none'>Price $0.</div><p>Due &amp; payable <strong>today</strong>.</p><p>Amount: $72.</p><script>Wrong amount</script><p hidden>Hidden</p>";
        let mut message = json!({"payload":{"mimeType":"text/html",
            "body":{"data":data_encoding::BASE64URL.encode(html)}}});
        add_message_text(&mut message);
        assert_eq!(message["body_text"], "Due & payable today. Amount: $72.");
    }

    #[test]
    fn thread_preserves_ids_order_and_spends_its_bounded_text_on_newest_messages() {
        let text = "é".repeat(MESSAGE_CHARS + 1);
        let messages: Vec<_> = (0..5).map(|id| {
            json!({"id":format!("message-{id}"),"payload":leaf("text/plain",text.as_bytes())})
        }).collect();
        let mut thread = json!({"id":"thread-1","messages":messages});
        add_thread_text(&mut thread);
        for (index, message) in thread["messages"].as_array().unwrap().iter().enumerate() {
            assert_eq!(message["id"], messages[index]["id"]);
            assert_eq!(message["payload"], messages[index]["payload"]);
            assert_eq!(message["body_text_truncated"], true);
        }
        assert!(thread["messages"][0]["body_text"].is_null());
        assert_eq!(
            thread["messages"][1]["body_text"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            MESSAGE_CHARS
        );
        assert_eq!(
            thread["messages"][4]["body_text"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            MESSAGE_CHARS
        );
    }
}

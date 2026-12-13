//! Unified Markdown/JSON/HTML/link/emoji formatter, chunker, and attachment classifier
//! for Telegram (HTML), WhatsApp (native markup), and iMessage/SMS (clean plain text).
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

pub const CHANNEL_MAX_CHARS: usize = 3900;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelStyle {
    TelegramHtml,
    WhatsApp,
    Plain,
}

impl ChannelStyle {
    pub fn for_channel(id: &str) -> Self {
        match id {
            "telegram" => Self::TelegramHtml,
            "whatsapp" => Self::WhatsApp,
            _ => Self::Plain,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactKind {
    Photo,
    Animation,
    Video,
    Audio,
    Document,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Photo => "image",
            Self::Animation => "animation",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
        }
    }

    pub fn telegram_route(self) -> (&'static str, &'static str) {
        match self {
            Self::Photo => ("sendPhoto", "photo"),
            Self::Animation => ("sendAnimation", "animation"),
            Self::Video => ("sendVideo", "video"),
            Self::Audio => ("sendAudio", "audio"),
            Self::Document => ("sendDocument", "document"),
        }
    }
}

/// Classify deliverable artifacts across Telegram, WhatsApp, and iMessage.
/// Covers images, GIFs, video, audio, PDF, HTML, JSON, CSV, Markdown, text, Office docs, and ZIP.
pub fn classify_artifact(filename: &str, mime: &str) -> Option<ArtifactKind> {
    let lower = filename.to_ascii_lowercase();
    let has_ext = |exts: &[&str]| exts.iter().any(|e| lower.ends_with(e));
    if mime == "image/gif" || lower.ends_with(".gif") {
        Some(ArtifactKind::Animation)
    } else if mime.starts_with("image/") || has_ext(&[".png", ".jpg", ".jpeg", ".webp"]) {
        Some(ArtifactKind::Photo)
    } else if mime.starts_with("video/") || has_ext(&[".mp4", ".mov", ".m4v", ".webm"]) {
        Some(ArtifactKind::Video)
    } else if mime.starts_with("audio/") || has_ext(&[".mp3", ".wav", ".ogg", ".m4a", ".aac"]) {
        Some(ArtifactKind::Audio)
    } else if matches!(
        mime,
        "application/pdf" | "text/html" | "application/json" | "text/csv" | "application/zip"
    ) || has_ext(&[
        ".pdf", ".html", ".htm", ".json", ".csv", ".md", ".txt", ".docx", ".xlsx", ".pptx", ".zip",
    ]) {
        Some(ArtifactKind::Document)
    } else {
        None
    }
}

fn escape_html(out: &mut String, text: &str, attr: bool) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

fn is_external_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:")
}

fn ensure_blank(out: &mut String) {
    let n = out.trim_end_matches('\n').len();
    if n > 0 {
        out.truncate(n);
        out.push_str("\n\n");
    }
}

fn ensure_nl(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn format_raw_json(input: &str, style: ChannelStyle) -> Option<String> {
    let trimmed = input.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let pretty = serde_json::to_string_pretty(&val).ok()?;
    Some(match style {
        ChannelStyle::TelegramHtml => {
            let mut out = String::from("<pre><code class=\"language-json\">");
            escape_html(&mut out, &pretty, false);
            out.push_str("</code></pre>");
            out
        }
        ChannelStyle::WhatsApp => format!("```\n{pretty}\n```"),
        ChannelStyle::Plain => pretty,
    })
}

/// Render Markdown (or raw JSON/HTML/text with links & emojis) for the target channel.
pub fn format_message(input: &str, style: ChannelStyle) -> String {
    if let Some(json_out) = format_raw_json(input, style) {
        return json_out;
    }
    let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let mut out = String::with_capacity(input.len() + 64);
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut links: Vec<Option<String>> = Vec::new();
    let (mut in_head, mut col, mut in_code, mut in_quote) = (false, 0usize, false, false);
    let is_html = style == ChannelStyle::TelegramHtml;
    let is_wa = style == ChannelStyle::WhatsApp;

    for event in Parser::new_ext(input, opts) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph if lists.is_empty() && !in_quote => ensure_blank(&mut out),
                Tag::Heading { .. } => {
                    ensure_blank(&mut out);
                    if is_html { out.push_str("<b>"); } else if is_wa { out.push('*'); }
                }
                Tag::BlockQuote(_) => {
                    ensure_blank(&mut out);
                    in_quote = true;
                    out.push_str(if is_html { "<blockquote>" } else if is_wa { "> " } else { "│ " });
                }
                Tag::CodeBlock(kind) => {
                    ensure_blank(&mut out);
                    in_code = true;
                    if is_html {
                        let lang = match &kind {
                            CodeBlockKind::Fenced(info) => info.split_whitespace().next().filter(|l| {
                                !l.is_empty() && l.len() <= 32
                                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
                            }),
                            CodeBlockKind::Indented => None,
                        };
                        match lang {
                            Some(l) => out.push_str(&format!("<pre><code class=\"language-{l}\">")),
                            None => out.push_str("<pre><code>"),
                        }
                    } else if is_wa {
                        out.push_str("```\n");
                    }
                }
                Tag::List(start) => {
                    if lists.is_empty() { ensure_blank(&mut out); } else { ensure_nl(&mut out); }
                    lists.push(start);
                }
                Tag::Item => {
                    ensure_nl(&mut out);
                    for _ in 0..lists.len().saturating_sub(1) { out.push_str("  "); }
                    match lists.last_mut() {
                        Some(Some(n)) => { out.push_str(&format!("{n}. ")); *n = n.saturating_add(1); }
                        _ => out.push_str("• "),
                    }
                }
                Tag::Strong => if is_html { out.push_str("<b>"); } else if is_wa { out.push('*'); },
                Tag::Emphasis => if is_html { out.push_str("<i>"); } else if is_wa { out.push('_'); },
                Tag::Strikethrough => if is_html { out.push_str("<s>"); } else if is_wa { out.push('~'); },
                Tag::Link { dest_url, .. } => {
                    let url = dest_url.trim().to_owned();
                    if is_external_url(&url) {
                        if is_html {
                            out.push_str("<a href=\"");
                            escape_html(&mut out, &url, true);
                            out.push_str("\">");
                        }
                        links.push(Some(url));
                    } else {
                        links.push(None);
                    }
                }
                Tag::Table(_) => ensure_blank(&mut out),
                Tag::TableHead => { in_head = true; col = 0; ensure_nl(&mut out); }
                Tag::TableRow => { col = 0; ensure_nl(&mut out); }
                Tag::TableCell => {
                    if col > 0 { out.push_str(" · "); }
                    col += 1;
                    if in_head {
                        if is_html { out.push_str("<b>"); } else if is_wa { out.push('*'); }
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    if is_html { out.push_str("</b>"); } else if is_wa { out.push('*'); }
                    out.push('\n');
                }
                TagEnd::Paragraph if !lists.is_empty() || in_quote => ensure_nl(&mut out),
                TagEnd::BlockQuote(_) => {
                    out.truncate(out.trim_end_matches('\n').len());
                    if is_html { out.push_str("</blockquote>"); }
                    in_quote = false;
                    out.push('\n');
                }
                TagEnd::CodeBlock => {
                    out.truncate(out.trim_end_matches('\n').len());
                    if is_html { out.push_str("</code></pre>"); } else if is_wa { out.push_str("\n```"); }
                    in_code = false;
                    out.push('\n');
                }
                TagEnd::List(_) => { lists.pop(); ensure_nl(&mut out); }
                TagEnd::Item | TagEnd::TableRow | TagEnd::Table => ensure_nl(&mut out),
                TagEnd::Strong => if is_html { out.push_str("</b>"); } else if is_wa { out.push('*'); },
                TagEnd::Emphasis => if is_html { out.push_str("</i>"); } else if is_wa { out.push('_'); },
                TagEnd::Strikethrough => if is_html { out.push_str("</s>"); } else if is_wa { out.push('~'); },
                TagEnd::Link => if let Some(Some(url)) = links.pop() {
                    if is_html { out.push_str("</a>"); } else if !out.ends_with(&url) { out.push_str(&format!(" ({url})")); }
                },
                TagEnd::TableHead => { in_head = false; ensure_nl(&mut out); }
                TagEnd::TableCell if in_head => if is_html { out.push_str("</b>"); } else if is_wa { out.push('*'); },
                _ => {}
            },
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => {
                if is_html { escape_html(&mut out, &t, false); } else { out.push_str(&t); }
            }
            Event::Code(c) => match style {
                ChannelStyle::TelegramHtml => { out.push_str("<code>"); escape_html(&mut out, &c, false); out.push_str("</code>"); }
                ChannelStyle::WhatsApp => { out.push('`'); out.push_str(&c); out.push('`'); }
                ChannelStyle::Plain => out.push_str(&c),
            },
            Event::SoftBreak | Event::HardBreak => {
                out.push('\n');
                if !in_code && in_quote && !is_html { out.push_str(if is_wa { "> " } else { "│ " }); }
            }
            Event::Rule => ensure_blank(&mut out),
            Event::TaskListMarker(done) => out.push_str(if done { "☑ " } else { "☐ " }),
            _ => {}
        }
    }
    out.trim().to_owned()
}

fn split_blocks(input: &str) -> Vec<String> {
    let (mut blocks, mut cur, mut fence) = (Vec::new(), String::new(), false);
    for line in input.replace("\r\n", "\n").lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") { fence = !fence; }
        if !fence && line.trim().is_empty() {
            if !cur.trim().is_empty() { blocks.push(std::mem::take(&mut cur)); }
        } else {
            if !cur.is_empty() { cur.push('\n'); }
            cur.push_str(line);
        }
    }
    if !cur.trim().is_empty() { blocks.push(cur); }
    blocks
}

fn slice_text(text: &str, max_chars: usize, escape_for_html: bool) -> Vec<String> {
    let limit = max_chars.max(64);
    let char_cost = |ch: char| if !escape_for_html { 1 } else { match ch { '&' => 5, '<' | '>' => 4, _ => 1 } };
    let (mut out, mut rest) = (Vec::new(), text.trim());
    while !rest.is_empty() {
        let (mut cost, mut hard) = (0usize, rest.len());
        for (idx, ch) in rest.char_indices() {
            let next = cost + char_cost(ch);
            if next > limit { hard = idx; break; }
            cost = next;
        }
        if hard == rest.len() {
            out.push(rest.to_owned());
            break;
        }
        let at = rest[..hard].rfind('\n').or_else(|| rest[..hard].rfind(char::is_whitespace))
            .filter(|&p| p > 0).unwrap_or(hard);
        let head = rest[..at].trim_end();
        if !head.is_empty() { out.push(head.to_owned()); }
        rest = rest[at..].trim_start();
    }
    out
}

/// Render input into 1+ valid `(formatted, plain_fallback)` chunks, each `<= max_chars`.
pub fn render_chunks(input: &str, style: ChannelStyle, max_chars: usize) -> Vec<(String, String)> {
    let limit = max_chars.max(128);
    let full = format_message(input, style);
    if full.is_empty() {
        return Vec::new();
    }
    if full.chars().count() <= limit {
        let plain = if style == ChannelStyle::Plain { full.clone() } else { format_message(input, ChannelStyle::Plain) };
        return vec![(full, plain)];
    }

    let mut out = Vec::new();
    let mut acc = String::new();
    let flush = |buf: &mut String, out: &mut Vec<(String, String)>| {
        if buf.trim().is_empty() { buf.clear(); return; }
        let formatted = format_message(buf, style);
        let plain = if style == ChannelStyle::Plain { formatted.clone() } else { format_message(buf, ChannelStyle::Plain) };
        if formatted.chars().count() <= limit {
            out.push((formatted, plain));
        } else {
            for slice in slice_text(&plain, limit, style == ChannelStyle::TelegramHtml) {
                let mut primary = slice.clone();
                if style == ChannelStyle::TelegramHtml {
                    primary.clear();
                    escape_html(&mut primary, &slice, false);
                }
                out.push((primary, slice));
            }
        }
        buf.clear();
    };

    for block in split_blocks(input) {
        let cand = if acc.is_empty() { block.clone() } else { format!("{acc}\n\n{block}") };
        if format_message(&cand, style).chars().count() <= limit {
            acc = cand;
        } else {
            flush(&mut acc, &mut out);
            if format_message(&block, style).chars().count() <= limit {
                acc = block;
            } else {
                for line in block.lines() {
                    let cand = if acc.is_empty() { line.to_owned() } else { format!("{acc}\n{line}") };
                    if format_message(&cand, style).chars().count() <= limit {
                        acc = cand;
                    } else {
                        flush(&mut acc, &mut out);
                        acc = line.to_owned();
                    }
                }
                flush(&mut acc, &mut out);
            }
        }
    }
    flush(&mut acc, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_markdown_links_tables_html_and_emojis_across_all_three_channels() {
        let md = "## 🚀 Launch\n\n**Status:** *live* & ~~beta~~ `v0.2` <raw>\n\n- [Docs](https://kageha.ai/a?x=1&y=2)\n- [Local](workspace/out.pdf)\n\n| Item | State |\n| --- | --- |\n| Video | ✅ |\n\n> Shipped 🎉";
        let tg = format_message(md, ChannelStyle::TelegramHtml);
        assert!(tg.contains("<b>🚀 Launch</b>") && tg.contains("<b>Status:</b> <i>live</i> &amp; <s>beta</s> <code>v0.2</code> &lt;raw&gt;"));
        assert!(tg.contains("• <a href=\"https://kageha.ai/a?x=1&amp;y=2\">Docs</a>"));
        assert!(tg.contains("• Local") && !tg.contains("workspace/out.pdf"));
        assert!(tg.contains("<b>Item</b> · <b>State</b>") && tg.contains("Video · ✅") && tg.contains("<blockquote>Shipped 🎉</blockquote>"));

        let wa = format_message(md, ChannelStyle::WhatsApp);
        assert!(wa.contains("*🚀 Launch*") && wa.contains("*Status:* _live_ & ~beta~ `v0.2` <raw>"));
        assert!(wa.contains("• Docs (https://kageha.ai/a?x=1&y=2)") && wa.contains("> Shipped 🎉"));

        let im = format_message(md, ChannelStyle::Plain);
        assert!(im.contains("🚀 Launch") && im.contains("Status: live & beta v0.2 <raw>"));
        assert!(im.contains("• Docs (https://kageha.ai/a?x=1&y=2)") && im.contains("│ Shipped 🎉"));
        assert!(!im.contains("**") && !im.contains("~~") && !im.contains("| --- |"));
    }

    #[test]
    fn formats_raw_json_and_preserves_plain_replies_and_chunks() {
        assert_eq!(format_message("Native channel reply", ChannelStyle::TelegramHtml), "Native channel reply");
        assert!(format_message(r#"{"ok":true,"clips":3}"#, ChannelStyle::TelegramHtml).contains("<pre><code class=\"language-json\">"));
        assert!(format_message(r#"{"ok":true,"clips":3}"#, ChannelStyle::WhatsApp).starts_with("```\n{"));

        let big = (0..25).map(|i| format!("**Item {i}:** {} 🚀\n\n", "hello world ".repeat(14))).collect::<String>();
        for style in [ChannelStyle::TelegramHtml, ChannelStyle::WhatsApp, ChannelStyle::Plain] {
            let chunks = render_chunks(&big, style, 600);
            assert!(chunks.len() >= 4);
            for (primary, plain) in &chunks {
                assert!(primary.chars().count() <= 600);
                assert_eq!(primary.matches("<b>").count(), primary.matches("</b>").count());
                assert!(!plain.contains("**"));
            }
        }
    }

    #[test]
    fn classifies_all_deliverable_artifact_types() {
        for (name, mime, expected) in [
            ("hero.png", "image/png", Some(ArtifactKind::Photo)),
            ("demo.gif", "image/gif", Some(ArtifactKind::Animation)),
            ("reel.mp4", "video/mp4", Some(ArtifactKind::Video)),
            ("note.wav", "audio/wav", Some(ArtifactKind::Audio)),
            ("brief.pdf", "application/pdf", Some(ArtifactKind::Document)),
            ("app.html", "text/html", Some(ArtifactKind::Document)),
            ("data.json", "application/json", Some(ArtifactKind::Document)),
            ("table.csv", "text/csv", Some(ArtifactKind::Document)),
            ("notes.md", "text/markdown", Some(ArtifactKind::Document)),
            ("bundle.zip", "application/zip", Some(ArtifactKind::Document)),
            ("script.py", "text/x-python", None),
        ] {
            assert_eq!(classify_artifact(name, mime), expected, "for {name}");
        }
    }

    #[test]
    fn handles_xss_links_nested_task_lists_zwj_emojis_json_arrays_and_oversized_blocks() {
        let md = "1. First 👨‍👩‍👧‍👦\n   - [x] Done 🇺🇸\n   - [ ] Pending [bad](javascript:alert(1)) & [mail](mailto:hi@example.com)\n2. Second `<script>x</script>`\n\n```json\n{\"a\":1,\"b\":\"<x>\"}\n```";
        let tg = format_message(md, ChannelStyle::TelegramHtml);
        assert!(tg.contains("1. First 👨‍👩‍👧‍👦"), "got: {tg}");
        assert!(tg.contains("  • ☑ Done 🇺🇸"), "got: {tg}");
        assert!(tg.contains("  • ☐ Pending bad &amp; <a href=\"mailto:hi@example.com\">mail</a>"), "got: {tg}");
        assert!(!tg.contains("javascript:"), "XSS url leaked: {tg}");
        assert!(tg.contains("<code>&lt;script&gt;x&lt;/script&gt;</code>"), "got: {tg}");
        assert!(tg.contains("<pre><code class=\"language-json\">{\"a\":1,\"b\":\"&lt;x&gt;\"}</code></pre>"), "got: {tg}");

        let wa = format_message(md, ChannelStyle::WhatsApp);
        assert!(wa.contains("1. First 👨‍👩‍👧‍👦") && wa.contains("• ☑ Done 🇺🇸") && !wa.contains("javascript:"));
        assert!(wa.contains("mail (mailto:hi@example.com)") && wa.contains("`<script>x</script>`"));

        let im = format_message(md, ChannelStyle::Plain);
        assert!(im.contains("1. First 👨‍👩‍👧‍👦") && im.contains("• ☑ Done 🇺🇸") && !im.contains("javascript:"));

        // Raw JSON array formatting
        assert!(format_message(r#"[1,{"ok":true}]"#, ChannelStyle::Plain).contains("\"ok\": true"));

        // Oversized single line with emojis and HTML characters splits cleanly without panicking or breaking UTF-8
        let giant = format!("🚀 <tag> {}", "🔥hello & <world> ".repeat(80));
        for style in [ChannelStyle::TelegramHtml, ChannelStyle::WhatsApp, ChannelStyle::Plain] {
            let chunks = render_chunks(&giant, style, 200);
            assert!(chunks.len() >= 5);
            for (primary, plain) in &chunks {
                assert!(primary.chars().count() <= 200, "exceeded 200 chars: {}", primary.chars().count());
                assert!(!plain.is_empty());
                if style == ChannelStyle::TelegramHtml {
                    assert!(!primary.contains("<tag>"));
                }
            }
        }
    }
}

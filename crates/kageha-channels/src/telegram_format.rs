//! Markdown → Telegram Bot API HTML formatter, safe chunker, and plain-text fallback.
//! Uses `pulldown-cmark` so all emitted Telegram HTML tags are guaranteed balanced and escaped.
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

pub const TELEGRAM_MAX_CHARS: usize = 3900;

fn escape_html(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_attr(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for ch in url.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_external_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:")
}

fn ensure_blank_line(out: &mut String) {
    let trimmed_len = out.trim_end_matches('\n').len();
    if trimmed_len > 0 {
        out.truncate(trimmed_len);
        out.push_str("\n\n");
    }
}

fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn render(markdown: &str, html: bool) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS);
    let parser = Parser::new_ext(markdown, opts);

    let mut out = String::with_capacity(markdown.len() + 64);
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    let mut link_stack: Vec<Option<String>> = Vec::new();
    let mut in_table_head = false;
    let mut table_cell_index = 0usize;
    let mut in_code_block = false;
    let mut in_blockquote = false;

    for event in parser {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    if list_stack.is_empty() && !in_blockquote {
                        ensure_blank_line(&mut out);
                    }
                }
                Tag::Heading { .. } => {
                    ensure_blank_line(&mut out);
                    if html {
                        out.push_str("<b>");
                    }
                }
                Tag::BlockQuote(_) => {
                    ensure_blank_line(&mut out);
                    in_blockquote = true;
                    if html {
                        out.push_str("<blockquote>");
                    } else {
                        out.push_str("│ ");
                    }
                }
                Tag::CodeBlock(kind) => {
                    ensure_blank_line(&mut out);
                    in_code_block = true;
                    if html {
                        let lang = match kind {
                            CodeBlockKind::Fenced(info) => info
                                .split_whitespace()
                                .next()
                                .filter(|l| {
                                    !l.is_empty()
                                        && l.len() <= 32
                                        && l.bytes().all(|b| {
                                            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+')
                                        })
                                })
                                .map(str::to_owned),
                            CodeBlockKind::Indented => None,
                        };
                        match lang {
                            Some(l) => out.push_str(&format!("<pre><code class=\"language-{l}\">")),
                            None => out.push_str("<pre><code>"),
                        }
                    }
                }
                Tag::List(start) => {
                    if list_stack.is_empty() {
                        ensure_blank_line(&mut out);
                    } else {
                        ensure_newline(&mut out);
                    }
                    list_stack.push(start);
                }
                Tag::Item => {
                    ensure_newline(&mut out);
                    let depth = list_stack.len().saturating_sub(1);
                    for _ in 0..depth {
                        out.push_str("  ");
                    }
                    match list_stack.last_mut() {
                        Some(Some(num)) => {
                            out.push_str(&format!("{num}. "));
                            *num = num.saturating_add(1);
                        }
                        _ => out.push_str("• "),
                    }
                }
                Tag::Strong => {
                    if html {
                        out.push_str("<b>");
                    }
                }
                Tag::Emphasis => {
                    if html {
                        out.push_str("<i>");
                    }
                }
                Tag::Strikethrough => {
                    if html {
                        out.push_str("<s>");
                    }
                }
                Tag::Link { dest_url, .. } => {
                    let url = dest_url.trim().to_owned();
                    if is_external_url(&url) {
                        if html {
                            out.push_str(&format!("<a href=\"{}\">", escape_attr(&url)));
                        }
                        link_stack.push(Some(url));
                    } else {
                        link_stack.push(None);
                    }
                }
                Tag::Table(_) => {
                    ensure_blank_line(&mut out);
                }
                Tag::TableHead => {
                    in_table_head = true;
                    table_cell_index = 0;
                    ensure_newline(&mut out);
                }
                Tag::TableRow => {
                    table_cell_index = 0;
                    ensure_newline(&mut out);
                }
                Tag::TableCell => {
                    if table_cell_index > 0 {
                        out.push_str(" · ");
                    }
                    table_cell_index += 1;
                    if html && in_table_head {
                        out.push_str("<b>");
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    if html {
                        out.push_str("</b>");
                    }
                    out.push('\n');
                }
                TagEnd::Paragraph => {
                    if !list_stack.is_empty() || in_blockquote {
                        ensure_newline(&mut out);
                    }
                }
                TagEnd::BlockQuote(_) => {
                    let trimmed = out.trim_end_matches('\n').len();
                    out.truncate(trimmed);
                    if html {
                        out.push_str("</blockquote>");
                    }
                    in_blockquote = false;
                    out.push('\n');
                }
                TagEnd::CodeBlock => {
                    let trimmed = out.trim_end_matches('\n').len();
                    out.truncate(trimmed);
                    if html {
                        out.push_str("</code></pre>");
                    }
                    in_code_block = false;
                    out.push('\n');
                }
                TagEnd::List(_) => {
                    list_stack.pop();
                    ensure_newline(&mut out);
                }
                TagEnd::Item => {
                    ensure_newline(&mut out);
                }
                TagEnd::Strong => {
                    if html {
                        out.push_str("</b>");
                    }
                }
                TagEnd::Emphasis => {
                    if html {
                        out.push_str("</i>");
                    }
                }
                TagEnd::Strikethrough => {
                    if html {
                        out.push_str("</s>");
                    }
                }
                TagEnd::Link => {
                    if let Some(Some(url)) = link_stack.pop() {
                        if html {
                            out.push_str("</a>");
                        } else if !out.ends_with(&url) {
                            out.push_str(&format!(" ({url})"));
                        }
                    }
                }
                TagEnd::TableHead => {
                    in_table_head = false;
                    ensure_newline(&mut out);
                }
                TagEnd::TableRow | TagEnd::Table => {
                    ensure_newline(&mut out);
                }
                TagEnd::TableCell => {
                    if html && in_table_head {
                        out.push_str("</b>");
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if html {
                    escape_html(&mut out, &text);
                } else {
                    out.push_str(&text);
                }
            }
            Event::Code(code) => {
                if html {
                    out.push_str("<code>");
                    escape_html(&mut out, &code);
                    out.push_str("</code>");
                } else {
                    out.push_str(&code);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if in_code_block {
                    out.push('\n');
                } else {
                    out.push('\n');
                    if in_blockquote && !html {
                        out.push_str("│ ");
                    }
                }
            }
            Event::Rule => {
                ensure_blank_line(&mut out);
            }
            Event::TaskListMarker(checked) => {
                out.push_str(if checked { "☑ " } else { "☐ " });
            }
            Event::Html(raw) | Event::InlineHtml(raw) => {
                // Never pass untrusted raw HTML through to Telegram's HTML parser.
                if html {
                    escape_html(&mut out, &raw);
                } else {
                    out.push_str(&raw);
                }
            }
            _ => {}
        }
    }

    out.trim().to_owned()
}

/// Convert Markdown into Telegram Bot API HTML (`parse_mode: "HTML"`).
pub fn markdown_to_html(markdown: &str) -> String {
    render(markdown, true)
}

/// Convert Markdown into clean plain text (used as fallback if Telegram rejects HTML).
pub fn markdown_to_plain(markdown: &str) -> String {
    render(markdown, false)
}

/// Split raw Markdown into logical blocks (paragraphs / fenced code blocks) without breaking fences.
fn split_markdown_blocks(input: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = String::new();
    let mut in_fence = false;

    for line in input.replace("\r\n", "\n").lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        }
        if !in_fence && line.trim().is_empty() {
            if !current.trim().is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
        } else {
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(line);
        }
    }
    if !current.trim().is_empty() {
        blocks.push(current);
    }
    blocks
}

fn split_plain_slices(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(64);
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if rest.chars().count() <= max_chars {
            out.push(rest.to_owned());
            break;
        }
        let hard_byte = rest.char_indices().nth(max_chars).map_or(rest.len(), |(b, _)| b);
        let split_at = rest[..hard_byte]
            .rfind('\n')
            .or_else(|| rest[..hard_byte].rfind(char::is_whitespace))
            .filter(|&pos| pos > 0)
            .unwrap_or(hard_byte);
        let head = rest[..split_at].trim_end();
        if !head.is_empty() {
            out.push(head.to_owned());
        }
        rest = rest[split_at..].trim_start();
    }
    out
}

/// Render Markdown into 1 or more valid Telegram HTML chunks, each `<= max_chars` characters,
/// returning `(html_chunk, plain_fallback_chunk)` pairs so each chunk can fall back cleanly.
pub fn render_chunks(markdown: &str, max_chars: usize) -> Vec<(String, String)> {
    let limit = max_chars.max(128);
    let full_html = markdown_to_html(markdown);
    if full_html.is_empty() {
        return Vec::new();
    }
    if full_html.chars().count() <= limit {
        return vec![(full_html, markdown_to_plain(markdown))];
    }

    let mut chunks = Vec::new();
    let mut current_md = String::new();

    let flush = |md: &mut String, out: &mut Vec<(String, String)>| {
        if md.trim().is_empty() {
            md.clear();
            return;
        }
        let html = markdown_to_html(md);
        let plain = markdown_to_plain(md);
        if html.chars().count() <= limit {
            out.push((html, plain));
        } else {
            for slice in split_plain_slices(&plain, limit) {
                let mut escaped = String::with_capacity(slice.len() + 16);
                escape_html(&mut escaped, &slice);
                out.push((escaped, slice));
            }
        }
        md.clear();
    };

    for block in split_markdown_blocks(markdown) {
        let candidate = if current_md.is_empty() {
            block.clone()
        } else {
            format!("{current_md}\n\n{block}")
        };
        if markdown_to_html(&candidate).chars().count() <= limit {
            current_md = candidate;
        } else {
            flush(&mut current_md, &mut chunks);
            if markdown_to_html(&block).chars().count() <= limit {
                current_md = block;
            } else {
                // Split a large single block by lines first, then plain slices.
                let mut line_acc = String::new();
                for line in block.lines() {
                    let cand = if line_acc.is_empty() {
                        line.to_owned()
                    } else {
                        format!("{line_acc}\n{line}")
                    };
                    if markdown_to_html(&cand).chars().count() <= limit {
                        line_acc = cand;
                    } else {
                        flush(&mut line_acc, &mut chunks);
                        line_acc = line.to_owned();
                    }
                }
                flush(&mut line_acc, &mut chunks);
            }
        }
    }
    flush(&mut current_md, &mut chunks);
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_common_markdown_to_valid_telegram_html() {
        let input = "## Status\n\n**What exists:** 3 clips & *your* `matcha.mp4`.\n\n- Check [docs](https://example.com/a?x=1&y=2)\n- Ignore [local](workspace/out.mp4)\n\n> Quoted note with <tag>\n\n```rust\nlet x = 1 < 2;\n```";
        let html = markdown_to_html(input);
        assert!(html.contains("<b>Status</b>"), "got: {html}");
        assert!(html.contains("<b>What exists:</b> 3 clips &amp; <i>your</i> <code>matcha.mp4</code>."), "got: {html}");
        assert!(html.contains("• Check <a href=\"https://example.com/a?x=1&amp;y=2\">docs</a>"), "got: {html}");
        assert!(html.contains("• Ignore local"), "got: {html}");
        assert!(!html.contains("workspace/out.mp4"), "got: {html}");
        assert!(html.contains("<blockquote>Quoted note with &lt;tag&gt;</blockquote>"), "got: {html}");
        assert!(html.contains("<pre><code class=\"language-rust\">let x = 1 &lt; 2;</code></pre>"), "got: {html}");
    }

    #[test]
    fn plain_text_is_preserved_verbatim() {
        assert_eq!(markdown_to_html("Native channel reply"), "Native channel reply");
        assert_eq!(markdown_to_plain("Native channel reply"), "Native channel reply");
    }

    #[test]
    fn renders_tables_and_strikethrough_cleanly() {
        let input = "| Clip | Status |\n| --- | --- |\n| clip1 | ~~draft~~ **done** |";
        let html = markdown_to_html(input);
        assert!(html.contains("<b>Clip</b> · <b>Status</b>"), "got: {html}");
        assert!(html.contains("clip1 · <s>draft</s> <b>done</b>"), "got: {html}");
        assert!(!html.contains("| --- |"), "got: {html}");
    }

    #[test]
    fn chunks_long_markdown_without_breaking_tags() {
        let mut big = String::new();
        for i in 0..30 {
            big.push_str(&format!("**Section {i}:** {}\n\n", "hello world ".repeat(15)));
        }
        let chunks = render_chunks(&big, 600);
        assert!(chunks.len() >= 5, "expected multiple chunks, got {}", chunks.len());
        for (html, plain) in &chunks {
            assert!(html.chars().count() <= 600, "chunk too long: {}", html.chars().count());
            assert_eq!(html.matches("<b>").count(), html.matches("</b>").count(), "unbalanced tags in: {html}");
            assert!(!plain.contains("**"), "raw markdown leaked in plain fallback: {plain}");
        }
    }
}

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde::Deserialize;
use std::{fmt::Write, ops::Range};

#[derive(Deserialize)]
pub(super) struct Figure {
    title: String,
    source: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    illustrative: bool,
    #[serde(flatten)]
    layout: Layout,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Layout {
    Comparison { panels: Vec<Panel> },
    Bars { unit: String, rows: Vec<Bar> },
    Timeline { entries: Vec<Panel> },
    Flow { entries: [Panel; 6], exception: FlowException },
}

#[derive(Deserialize)]
struct Panel {
    label: String,
    detail: String,
}

#[derive(Deserialize)]
struct FlowException {
    from: usize,
    label: String,
    detail: String,
}

#[derive(Deserialize)]
struct Bar {
    label: String,
    value: f64,
}

pub(super) enum Block {
    Figure(Figure),
    InvalidFigure,
    PageBreak,
}

pub(super) enum Element<'a> {
    Markdown(Event<'a>),
    Special(Range<usize>, Block),
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn label(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}

impl Figure {
    fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 8 * 1024 {
            return None;
        }
        let figure: Self = serde_json::from_str(raw).ok()?;
        if !label(&figure.title, 180)
            || figure.source.len() > 2048
            || !super::safe_link(&figure.source)
            || (!figure.note.is_empty() && !label(&figure.note, 600))
        {
            return None;
        }
        let valid_panels = |panels: &[Panel]| {
            panels
                .iter()
                .all(|panel| label(&panel.label, 90) && label(&panel.detail, 550))
        };
        let valid = match &figure.layout {
            Layout::Comparison { panels } => panels.len() == 2 && valid_panels(panels),
            Layout::Timeline { entries } => {
                (2..=6).contains(&entries.len()) && valid_panels(entries)
            }
            Layout::Flow { entries, exception } => {
                entries.iter().all(|step| label(&step.label, 65) && label(&step.detail, 160))
                    && (4..=6).contains(&exception.from)
                    && label(&exception.label, 90)
                    && label(&exception.detail, 300)
            }
            Layout::Bars { unit, rows } => {
                label(unit, 35)
                    && (2..=8).contains(&rows.len())
                    && rows.iter().all(|row| {
                        label(&row.label, 100) && row.value.is_finite() && row.value >= 0.0
                    })
                    && rows.iter().any(|row| row.value > 0.0)
            }
        };
        valid.then_some(figure)
    }

    pub(super) fn html(&self) -> String {
        let mut html = format!(
            "<div class=\"report-figure\" role=\"group\" style=\"margin:20px 0;padding:15px;background-color:#f0f5f3;border:1px solid #c7dad7;border-radius:7px;color:#183530\"><strong style=\"display:block;margin-bottom:9px\">{}</strong>",
            escape(&self.title),
        );
        match &self.layout {
            Layout::Comparison { panels } => {
                html.push_str("<table class=\"report-comparison\" role=\"presentation\" width=\"100%\" style=\"border-collapse:separate;border-spacing:5px;width:100%;table-layout:fixed\"><tr>");
                for (panel, color) in panels.iter().zip(["#dcece8", "#f7e6d6"]) {
                    let _ = write!(html, "<td width=\"50%\" valign=\"top\" bgcolor=\"{color}\" style=\"padding:10px;background-color:{color};border:0;vertical-align:top\"><strong>{}</strong><br>{}</td>", escape(&panel.label), escape(&panel.detail));
                }
                html.push_str("</tr></table>");
            }
            Layout::Bars { unit, rows } => {
                let max = rows.iter().map(|row| row.value).fold(0.0, f64::max);
                let unit = escape(unit);
                let _ = write!(
                    html,
                    "<div style=\"font-size:12px;color:#365750\">Scale: 0 to {max} {unit}</div>"
                );
                for row in rows {
                    let width = (row.value / max * 100.0).round() as u8;
                    let _ = write!(html, "<div style=\"margin-top:6px;font-size:14px\">{} <strong>{} {unit}</strong></div>", escape(&row.label), row.value);
                    if width > 0 {
                        let _ = write!(html, "<table role=\"presentation\" width=\"{width}%\" style=\"width:{width}%;border-collapse:collapse\"><tr><td height=\"10\" bgcolor=\"#2b796a\" style=\"height:10px;line-height:10px;font-size:1px;background-color:#2b796a;padding:0;border:0\">&nbsp;</td></tr></table>");
                    }
                }
            }
            Layout::Timeline { entries } => {
                html.push_str("<ol style=\"margin:0;padding-left:27px\">");
                for entry in entries {
                    let _ = write!(html, "<li style=\"padding:4px 0 7px 8px;border-left:2px solid #89aca3\"><strong>{}</strong><br>{}</li>", escape(&entry.label), escape(&entry.detail));
                }
                html.push_str("</ol>");
            }
            Layout::Flow { entries, exception } => flow_html(&mut html, entries, exception),
        }
        if self.illustrative {
            html.push_str("<div style=\"font-size:13px;margin-top:7px\"><strong>Illustration</strong> based on the cited source.</div>");
        }
        if !self.note.is_empty() {
            let _ = write!(
                html,
                "<div style=\"font-size:13px;margin-top:7px\">{}</div>",
                escape(&self.note)
            );
        }
        let _ = writeln!(
            html,
            "<a style=\"font-size:13px;color:#14625f\" href=\"{}\">Figure source</a></div>",
            escape(&self.source)
        );
        html
    }

    pub(super) fn plain(&self) -> String {
        let mut text = format!("{}\n", self.title);
        match &self.layout {
            Layout::Comparison { panels } => {
                for panel in panels {
                    let _ = writeln!(text, "{} - {}", panel.label, panel.detail);
                }
            }
            Layout::Bars { rows, unit } => {
                for row in rows {
                    let _ = writeln!(text, "{} - {} {}", row.label, row.value, unit);
                }
            }
            Layout::Timeline { entries } => {
                for (index, entry) in entries.iter().enumerate() {
                    let _ = writeln!(text, "{}. {} - {}", index + 1, entry.label, entry.detail);
                }
            }
            Layout::Flow { entries, exception } => {
                for (index, step) in entries.iter().enumerate() {
                    let _ = writeln!(text, "{}. {} - {}", index + 1, step.label, step.detail);
                }
                let _ = writeln!(text, "Exception at step {}: {} - {}",
                    exception.from, exception.label, exception.detail);
            }
        }
        if self.illustrative {
            text.push_str("Illustration based on the cited source.\n");
        }
        if !self.note.is_empty() {
            let _ = writeln!(text, "{}", self.note);
        }
        let _ = writeln!(text, "Figure source: {}", self.source);
        text
    }
}

fn flow_html(html: &mut String, entries: &[Panel; 6], exception: &FlowException) {
    html.push_str(r#"<div class="report-flow" style="background:#102c31;color:#e9f4f3;padding:16px 14px;border-radius:8px"><table role="presentation" width="100%" style="width:100%;table-layout:fixed;border-collapse:separate;border-spacing:0;border:0"><colgroup><col width="30%"><col width="5%"><col width="30%"><col width="5%"><col width="30%"></colgroup><tr>"#);
    let arrow = |html: &mut String, direction: char| {
        let _ = write!(html, r#"<td aria-hidden="true" style="text-align:center;color:#83dfce;font-size:20px;border:0;padding:0">{direction}</td>"#);
    };
    let step = |html: &mut String, index: usize| {
        let panel = &entries[index];
        let _ = write!(html, r#"<td style="padding:11px;background:#1b4247;border:1px solid #477379;border-radius:6px;vertical-align:top;color:#e9f4f3;font-size:0.95em;overflow-wrap:anywhere"><strong style="color:#83dfce">{}. {}</strong><br>{}</td>"#,
            index + 1, escape(&panel.label), escape(&panel.detail));
    };
    step(html, 0);
    arrow(html, '→');
    step(html, 1);
    arrow(html, '→');
    step(html, 2);
    html.push_str(r#"</tr><tr><td colspan="4" style="border:0;padding:0"></td>"#);
    arrow(html, '↓');
    html.push_str("</tr><tr>");
    step(html, 5);
    arrow(html, '←');
    step(html, 4);
    arrow(html, '←');
    step(html, 3);
    html.push_str("</tr><tr>");
    let branch_column = (6 - exception.from) * 2;
    for column in 0..5 {
        let symbol = if column == branch_column { "↓" } else { "" };
        let _ = write!(html, r#"<td aria-hidden="true" style="text-align:center;color:#ffd6a0;font-size:20px;border:0;padding:0">{symbol}</td>"#);
    }
    let _ = write!(html, r#"</tr></table><div style="padding:10px;background:#3b352c;border:1px solid #ffd6a0;border-radius:6px"><strong style="color:#ffd6a0">{} (from step {})</strong><br>{}</div></div>"#,
        escape(&exception.label), exception.from, escape(&exception.detail));
}

pub(super) fn elements(source: &str, options: Options) -> impl Iterator<Item = Element<'_>> {
    let mut depth = 0usize;
    let mut events = Parser::new_ext(source, options).into_offset_iter();
    std::iter::from_fn(move || {
        let (event, mut range) = events.next()?;
        let block = match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(ref info)))
                if depth == 0 && info.as_ref() == "report-figure" =>
            {
                let mut raw = String::new();
                for (item, offset) in events.by_ref() {
                    if item == Event::End(TagEnd::CodeBlock) {
                        range.end = range.end.max(offset.end);
                        break;
                    }
                    if let Event::Text(text) = item {
                        raw.push_str(&text);
                    }
                }
                Some(Figure::parse(&raw).map_or(Block::InvalidFigure, Block::Figure))
            }
            Event::Start(Tag::HtmlBlock)
                if depth == 0 && source[range.clone()].trim() == "<!-- report-page-break -->" =>
            {
                for (item, offset) in events.by_ref() {
                    if item == Event::End(TagEnd::HtmlBlock) {
                        range.end = range.end.max(offset.end);
                        break;
                    }
                }
                Some(Block::PageBreak)
            }
            Event::Start(_) => {
                depth += 1;
                None
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                None
            }
            _ => None,
        };
        Some(match block {
            Some(block) => Element::Special(range, block),
            None => Element::Markdown(event),
        })
    })
}

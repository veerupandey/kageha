use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde::Deserialize;
use std::{fmt::Write, ops::Range};

#[derive(Deserialize)]
pub struct Figure {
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
    Comparison {
        panels: Vec<Panel>,
    },
    Bars {
        unit: String,
        rows: Vec<Bar>,
    },
    Timeline {
        #[serde(alias = "steps", alias = "stages", alias = "nodes", alias = "items")]
        entries: Vec<Panel>,
    },
    Flow {
        #[serde(alias = "steps", alias = "stages", alias = "nodes", alias = "items")]
        entries: Vec<Panel>,
        #[serde(default)]
        exception: Option<FlowException>,
    },
}

#[derive(Deserialize)]
struct Panel {
    label: String,
    detail: String,
}

fn deserialize_step_index<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StepIndex {
        Num(usize),
        Str(String),
    }
    match StepIndex::deserialize(deserializer)? {
        StepIndex::Num(n) => Ok(n),
        StepIndex::Str(s) => s
            .trim()
            .parse::<usize>()
            .map_err(|_| serde::de::Error::custom("expected positive integer step index")),
    }
}

#[derive(Deserialize)]
struct FlowException {
    #[serde(deserialize_with = "deserialize_step_index")]
    from: usize,
    label: String,
    detail: String,
}

#[derive(Deserialize)]
struct Bar {
    label: String,
    value: f64,
}

pub enum Block {
    Figure(Figure),
    InvalidFigure(String),
    PageBreak,
}

pub enum Element<'a> {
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
    fn parse(raw: &str) -> Result<Self, String> {
        if raw.len() > 8 * 1024 {
            return Err("figure JSON exceeds 8 KiB".into());
        }
        let figure: Self =
            serde_json::from_str(raw).map_err(|err| format!("invalid JSON schema ({err})"))?;
        if !label(&figure.title, 180) {
            return Err("title must be non-empty, <= 180 chars, with no control characters".into());
        }
        if figure.source.len() > 2048 || !super::safe_link(&figure.source) {
            return Err("source must be a valid http(s) URL <= 2048 chars".into());
        }
        if !figure.note.is_empty() && !label(&figure.note, 600) {
            return Err("note must be <= 600 chars with no control characters".into());
        }
        let check_panels = |kind: &str, panels: &[Panel], max_label: usize, max_detail: usize| {
            for (i, panel) in panels.iter().enumerate() {
                if !label(&panel.label, max_label) {
                    return Err(format!(
                        "{kind} item {} label must be non-empty and <= {max_label} chars",
                        i + 1
                    ));
                }
                if !label(&panel.detail, max_detail) {
                    return Err(format!(
                        "{kind} item {} detail must be non-empty and <= {max_detail} chars",
                        i + 1
                    ));
                }
            }
            Ok(())
        };
        match &figure.layout {
            Layout::Comparison { panels } => {
                if panels.len() != 2 {
                    return Err(format!(
                        "comparison requires exactly 2 panels, got {}",
                        panels.len()
                    ));
                }
                check_panels("comparison", panels, 90, 550)?;
            }
            Layout::Timeline { entries } => {
                if !(2..=6).contains(&entries.len()) {
                    return Err(format!(
                        "timeline requires 2 to 6 entries, got {}",
                        entries.len()
                    ));
                }
                check_panels("timeline", entries, 90, 550)?;
            }
            Layout::Flow { entries, exception } => {
                if !(2..=6).contains(&entries.len()) {
                    return Err(format!(
                        "flow requires 2 to 6 entries, got {}",
                        entries.len()
                    ));
                }
                check_panels("flow", entries, 90, 300)?;
                if let Some(ex) = exception {
                    if !(1..=entries.len()).contains(&ex.from) {
                        return Err(format!(
                            "flow exception.from ({}) must be between 1 and {}",
                            ex.from,
                            entries.len()
                        ));
                    }
                    if !label(&ex.label, 90) || !label(&ex.detail, 300) {
                        return Err(
                            "flow exception label (<= 90 chars) and detail (<= 300 chars) must be non-empty"
                                .into(),
                        );
                    }
                }
            }
            Layout::Bars { unit, rows } => {
                if !label(unit, 35) {
                    return Err("bars unit must be non-empty and <= 35 chars".into());
                }
                if !(2..=8).contains(&rows.len()) {
                    return Err(format!("bars requires 2 to 8 rows, got {}", rows.len()));
                }
                for (i, row) in rows.iter().enumerate() {
                    if !label(&row.label, 100) || !row.value.is_finite() || row.value < 0.0 {
                        return Err(format!(
                            "bars row {} needs a valid label (<= 100 chars) and non-negative finite value",
                            i + 1
                        ));
                    }
                }
                if !rows.iter().any(|row| row.value > 0.0) {
                    return Err("bars requires at least one row with value > 0".into());
                }
            }
        }
        Ok(figure)
    }

    pub fn html(&self) -> String {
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
            Layout::Flow { entries, exception } => flow_html(&mut html, entries, exception.as_ref()),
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

    pub fn plain(&self) -> String {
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
                if let Some(exception) = exception {
                    let _ = writeln!(text, "Exception at step {}: {} - {}",
                        exception.from, exception.label, exception.detail);
                }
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

fn flow_html(html: &mut String, entries: &[Panel], exception: Option<&FlowException>) {
    html.push_str(r#"<div class="report-flow" style="background:#102c31;color:#e9f4f3;padding:16px 14px;border-radius:8px">"#);
    let arrow = |html: &mut String, direction: char| {
        let _ = write!(html, r#"<td aria-hidden="true" style="text-align:center;color:#83dfce;font-size:20px;border:0;padding:0">{direction}</td>"#);
    };
    let step = |html: &mut String, index: usize| {
        let panel = &entries[index];
        let _ = write!(html, r#"<td style="padding:11px;background:#1b4247;border:1px solid #477379;border-radius:6px;vertical-align:top;color:#e9f4f3;font-size:0.95em;overflow-wrap:anywhere"><strong style="color:#83dfce">{}. {}</strong><br>{}</td>"#,
            index + 1, escape(&panel.label), escape(&panel.detail));
    };
    if entries.len() == 6 {
        html.push_str(r#"<table role="presentation" width="100%" style="width:100%;table-layout:fixed;border-collapse:separate;border-spacing:0;border:0"><colgroup><col width="30%"><col width="5%"><col width="30%"><col width="5%"><col width="30%"></colgroup><tr>"#);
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
        if let Some(ex) = exception.filter(|ex| (4..=6).contains(&ex.from)) {
            html.push_str("</tr><tr>");
            let branch_column = (6 - ex.from) * 2;
            for column in 0..5 {
                let symbol = if column == branch_column { "↓" } else { "" };
                let _ = write!(html, r#"<td aria-hidden="true" style="text-align:center;color:#ffd6a0;font-size:20px;border:0;padding:0">{symbol}</td>"#);
            }
        }
        html.push_str("</tr></table>");
    } else {
        html.push_str(r#"<table role="presentation" width="100%" style="width:100%;table-layout:fixed;border-collapse:separate;border-spacing:0;border:0"><tr>"#);
        for index in 0..entries.len() {
            if index > 0 {
                arrow(html, '→');
            }
            step(html, index);
        }
        html.push_str("</tr></table>");
    }
    if let Some(ex) = exception {
        let _ = write!(html, r#"<div style="margin-top:8px;padding:10px;background:#3b352c;border:1px solid #ffd6a0;border-radius:6px"><strong style="color:#ffd6a0">{} (from step {})</strong><br>{}</div>"#,
            escape(&ex.label), ex.from, escape(&ex.detail));
    }
    html.push_str("</div>");
}

pub fn elements(source: &str, options: Options) -> impl Iterator<Item = Element<'_>> {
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
                Some(match Figure::parse(&raw) {
                    Ok(figure) => Block::Figure(figure),
                    Err(reason) => Block::InvalidFigure(reason),
                })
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

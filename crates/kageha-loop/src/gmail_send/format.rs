use pulldown_cmark::{html, Event, Options, Tag, TagEnd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

mod figures;

pub(crate) const REPORT_GUIDANCE: &str = "Write the email reply in readable Markdown with headings, lists, emphasis and source links where helpful. Put answers to ordinary follow-ups, requests for more examples, and explanations directly in the email body. Treat attachments from older messages as reference material. Create a file when the current request asks for a standalone report or an attachment, or when running a scheduled report. Save the finished report under outputs/ in the owner's requested format or as HTML by default. For an HTML or PDF report, call write_file with format=markdown-report, Markdown content, and the matching .html or .pdf extension. When the owner wants a full inline report with its attachment, pass inline_email=true on the final report so the backend can use that exact edited Markdown as the email body. If the owner asks for both PDF and HTML, build both from the same source and set inline_email on the primary attachment. Keep the complete report in the final answer for the run's chat. Start a standalone report with one descriptive H1, a short lead with the main finding, clear H2 sections, and direct source links. When a sourced visual helps, use a fenced report-figure JSON block with title, direct HTTPS or HTTP source URL, optional note, and kind=comparison with two panels of {label,detail}, kind=bars with a unit and rows of {label,value}, kind=timeline with two to six entries of {label,detail}, or kind=flow with exactly six entries of {label,detail} and exception={from,label,detail}. A flow draws labeled boxes and arrows. Use from=4, 5, or 6 to connect the exception to a step in its lower row. Keep flow labels under 65 bytes and step descriptions under 160 bytes. Place <!-- report-landscape --> on the first line with a blank line after it to make a wide PDF. Use nonnegative comparable numbers with units and periods for bars. Set illustrative=true on an explanatory rendering that illustrates a concept or reconstructs an event. Explain what the figure shows and preserve its link. For explicit section page breaks, put <!-- report-page-break --> on a standalone line with blank lines around it. Review the full report for heading order, source links, figure labels and section breaks. Attach additional formats only when the owner requests them. If PDF rendering is unavailable, use the HTML version and say so.";

const INVALID_FIGURE_TEXT: &str = "A figure could not be displayed.";

fn safe_link(destination: &str) -> bool {
    url::Url::parse(destination).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn report_markup(
    source: &str,
    paginate: bool,
    mut invalid_figure: impl FnMut() -> String,
) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut link_suppressed = false;
    let events = figures::elements(source, options).filter_map(|element| {
        let event = match element {
            figures::Element::Markdown(event) => event,
            figures::Element::Special(_, figures::Block::Figure(figure)) => {
                return Some(Event::Html(figure.html().into()));
            }
            figures::Element::Special(_, figures::Block::InvalidFigure) => {
                return Some(Event::Html(invalid_figure().into()));
            }
            figures::Element::Special(_, figures::Block::PageBreak) => {
                return paginate
                    .then(|| Event::Html("<div class=\"report-page-break\"></div>\n".into()));
            }
        };
        match event {
            Event::Html(text) | Event::InlineHtml(text) => Some(Event::Text(text)),
            Event::Start(Tag::Image { .. }) | Event::End(TagEnd::Image) => None,
            Event::Start(Tag::Link { ref dest_url, .. }) if !safe_link(dest_url) => {
                link_suppressed = true;
                None
            }
            Event::End(TagEnd::Link) if link_suppressed => {
                link_suppressed = false;
                None
            }
            Event::SoftBreak => Some(Event::HardBreak),
            other => Some(other),
        }
    });
    let mut content = String::new();
    html::push_html(&mut content, events);
    content
}

pub(super) fn plain(source: &str) -> String {
    let mut plain = String::new();
    let mut cursor = 0;
    for element in figures::elements(
        source,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH,
    ) {
        let figures::Element::Special(range, block) = element else {
            continue;
        };
        plain.push_str(&source[cursor..range.start]);
        match block {
            figures::Block::Figure(figure) => plain.push_str(&figure.plain()),
            figures::Block::InvalidFigure => {
                plain.push_str(INVALID_FIGURE_TEXT);
                plain.push('\n');
            }
            figures::Block::PageBreak => {}
        }
        cursor = range.end;
    }
    plain.push_str(&source[cursor..]);
    plain
}

pub(super) fn email(source: &str) -> String {
    let mut page = String::from(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<style>
.kageha-email h1,.kageha-email h2,.kageha-email h3{margin:22px 0 8px;line-height:1.3;color:#163e38}
.kageha-email h1{font-family:Georgia,'Times New Roman',serif;font-size:32px;line-height:1.15;margin-top:0}
.kageha-email h1+p{font-size:17px;line-height:1.5;color:#2e504b;margin-bottom:18px}
.kageha-email h2{font-size:22px;padding-bottom:4px;border-bottom:1px solid #cbdcd8}.kageha-email h3{font-size:17px}
.kageha-email p{margin:0 0 13px}.kageha-email ul,.kageha-email ol{padding-left:24px;margin:0 0 15px}.kageha-email li{margin:4px 0}
.kageha-email a{color:#175e58;text-decoration:underline;overflow-wrap:anywhere}.kageha-email table{border-collapse:collapse;margin:12px 0 16px;max-width:100%}
.kageha-email th,.kageha-email td{padding:7px 10px;border:1px solid #cbdcd8;vertical-align:top}.kageha-email th{background-color:#edf4f2;text-align:left}
.kageha-email .report-figure table{margin:0}
.kageha-email blockquote{margin:12px 0;padding:0 0 0 12px;border-left:3px solid #7894a5}
.kageha-email pre{white-space:pre-wrap;word-wrap:break-word;padding:12px;background-color:#eef3f6;color:#172630}
@media screen and (max-width:480px){.kageha-email h1{font-size:27px}.kageha-email h2{font-size:20px}.kageha-email .report-comparison td{display:block;width:auto;margin-bottom:5px}}
</style></head><body><div class="kageha-email" style="font-family:Arial,Helvetica,sans-serif;font-size:16px;line-height:1.6;color:#24333e;background-color:#ffffff;max-width:680px;margin:0 auto;padding:12px 8px;overflow-wrap:anywhere;word-wrap:break-word">"#,
    );
    page.push_str(&report_markup(source, false, || {
        format!("<p>{INVALID_FIGURE_TEXT}</p>\n")
    }));
    page.push_str("</div></body></html>\r\n");
    page
}

fn report_html(source: &str) -> io::Result<String> {
    let landscape = source.split_once('\n')
        .filter(|(line, _)| line.trim() == "<!-- report-landscape -->");
    let source = landscape.map_or(source, |(_, body)| body);
    let mut invalid_figure = false;
    let body = report_markup(source, true, || {
        invalid_figure = true;
        String::new()
    });
    if invalid_figure {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "A report-figure block has invalid data. Check its kind, source URL and required fields."));
    }
    let mut page = String::from(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<title>Kageha report</title><style>
:root{color-scheme:light;font:16px/1.62 system-ui,sans-serif;color:#20313d;background:#eef3f1}
body{margin:0;padding:32px 18px}main{box-sizing:border-box;max-width:800px;margin:auto;padding:40px 49px;background:#fff;border-top:5px solid #235d53;border-radius:4px;overflow-wrap:anywhere}
h1,h2,h3,h4{line-height:1.22;color:#163e38;break-after:avoid}h1{font:700 2.55rem/1.12 Georgia,serif;margin:0 0 12px}h1+p{font-size:1.08rem;color:#2e504b;margin-bottom:20px}
h2{font-size:1.5rem;margin:27px 0 11px;padding-bottom:5px;border-bottom:1px solid #cbdcd8}h3{font-size:1.1rem;margin:19px 0 7px}
p{margin:0 0 12px}ul,ol{padding-left:24px;margin:0 0 14px}li{margin:4px 0}a{color:#14625f;text-decoration:underline;text-underline-offset:2px}blockquote{margin:14px 0;padding:2px 13px;border-left:3px solid #45817e;background:#eef5f4}
table{width:100%;border-collapse:collapse;margin:12px 0 18px;font-size:.94rem}th,td{padding:7px 9px;text-align:left;border:1px solid #cbdadd;vertical-align:top}th{background:#e5f0ef}pre{white-space:pre-wrap;padding:11px;background:#eff4f5}hr{border:0;border-top:1px solid #cbdcd8;margin:20px 0}
.report-figure{break-inside:avoid;print-color-adjust:exact;-webkit-print-color-adjust:exact}.report-figure table{margin:0}.report-figure td{border:0}
@media screen and (max-width:550px){body{padding:0}main{padding:25px 19px}h1{font-size:1.85rem}.report-comparison td{display:block;width:auto;margin-bottom:5px}}
@page{size:letter;margin:14mm 16mm;@bottom-right{content:counter(page) " / " counter(pages);font:9pt Arial,sans-serif;color:#536472}}
@media print{
:root{background:white;font:10.5pt/1.41 Arial,Helvetica,sans-serif}body,main{padding:0}main{border:0;border-radius:0}
h1{font-size:26pt;margin-bottom:8px}h1+p{font-size:10.5pt;margin-bottom:11px}
h2{margin:14px 0 8px;break-after:avoid-page}h3{font-size:12pt;margin:9px 0 5px}
p{margin-bottom:6px}p,li{orphans:2;widows:2}tr,blockquote{break-inside:avoid}thead{display:table-header-group}
.report-figure{margin:9px 0!important;padding:10px!important;line-height:1.33}.report-comparison td{padding:7px!important}
.report-page-break{break-before:page}.report-page-break:first-child,.report-page-break:last-child,.report-page-break+.report-page-break{display:none}.report-page-break+h2{margin-top:0}
}
"#,
    );
    if landscape.is_some() {
        page.push_str("@page{size:letter landscape}\n@media print{main{max-width:none}}\n");
    }
    page.push_str("</style></head><body><main>");
    page.push_str(&body);
    page.push_str("</main></body></html>\n");
    Ok(page)
}

pub(crate) fn report(path: &str, source: &str) -> io::Result<Vec<u8>> {
    if source.trim().is_empty() || source.len() > 192 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Report Markdown must be between 1 and 192 KiB.",
        ));
    }
    match Path::new(path).extension().and_then(|value| value.to_str()) {
        Some("html") => Ok(report_html(source)?.into_bytes()),
        Some("pdf") => pdf(&report_html(source)?),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose an .html or .pdf filename for a Markdown report.",
        )),
    }
}

fn chromium() -> Option<PathBuf> {
    if let Some(executable) = std::env::var_os("KAGEHA_REPORT_CHROMIUM") {
        let candidate = PathBuf::from(executable);
        return (candidate.is_absolute() && candidate.is_file()).then_some(candidate);
    }
    [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|candidate| candidate.is_file())
}

fn pdf(html: &str) -> io::Result<Vec<u8>> {
    let executable = chromium().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "PDF rendering needs Chromium on the Kageha backend. Use an HTML report for this run.",
        )
    })?;
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("report.html");
    fs::write(&source, html)?;
    let input = url::Url::from_file_path(source)
        .map_err(|_| io::Error::other("Invalid temporary report path"))?;
    let output = temp.path().join("report.pdf");
    let option = |prefix: &str, path: &Path| {
        let mut argument = OsString::from(prefix);
        argument.push(path);
        argument
    };
    let mut command = Command::new(executable);
    #[cfg(unix)]
    command.process_group(0);
    let mut process = command
        .args([
            "--headless",
            "--disable-background-networking",
            "--disable-extensions",
            "--disable-sync",
            "--no-first-run",
            "--no-default-browser-check",
            "--no-pdf-header-footer",
            "--password-store=basic",
            "--use-mock-keychain",
            "--host-resolver-rules=MAP * ~NOTFOUND",
        ])
        .arg(option("--user-data-dir=", &temp.path().join("profile")))
        .arg(option("--print-to-pdf=", &output))
        .arg(input.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            // The still-running child leads its own group of renderer processes.
            unsafe {
                libc::kill(-(process.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = process.kill();
            let _ = process.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "PDF rendering timed out. Use an HTML report for this run.",
            ));
        }
        thread::sleep(Duration::from_millis(50));
    };
    if !status.success() || !output.is_file() {
        return Err(io::Error::other(
            "Chromium could not render the PDF. Check the configured browser or use an HTML report for this run.",
        ));
    }
    if fs::metadata(&output)?.len() > super::MAX_ATTACHMENT_BYTES {
        return Err(io::Error::other(
            "The PDF exceeds the attachment limit. Use an HTML report for this run.",
        ));
    }
    let bytes = fs::read(output)?;
    if !bytes.starts_with(b"%PDF-") {
        return Err(io::Error::other(
            "The renderer did not produce a PDF. Use an HTML report for this run.",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_keeps_structure_but_never_embeds_source_html_or_images() {
        let input = "# News\n\n- **Headline** [Source](https://example.org/article?a=1&b=2)\n- [Unsafe](javascript:alert%281%29) ![Chart](https://example.org/pixel.png)\n\n<table onload=alert(1)></table>\n\n| Signal | Detail |\n| --- | --- |\n| Launch | On track |";
        let formatted = email(input);
        assert!(formatted.contains("<h1>News</h1>"));
        assert!(formatted.contains("<strong>Headline</strong>"));
        assert!(formatted.contains("href=\"https://example.org/article?a=1&amp;b=2\""));
        assert!(formatted.contains("Unsafe Chart"));
        assert!(formatted.contains("&lt;table onload=alert(1)&gt;"));
        assert!(formatted.contains("<th>Signal</th>"));
        assert!(!formatted.contains("javascript:"));
        assert!(!formatted.contains("pixel.png"));
        assert!(!formatted.contains("<table onload="));
    }

    #[test]
    fn renders_a_self_contained_report_and_validates_the_file_type() {
        let html = String::from_utf8(
            report("outputs/brief.html", "# AI news brief\n\n- Main finding.").unwrap(),
        )
        .unwrap();
        assert!(html.contains("default-src 'none'"));
        assert!(html.contains("<h1>AI news brief</h1>"));
        assert!(html.contains("@media print"));
        assert_eq!(
            report("outputs/brief.docx", "# News").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(report("outputs/brief.html", "   ").is_err());
    }

    #[test]
    fn renders_static_figures_and_plain_alternatives() {
        let content = r#"# Briefing

```report-figure
{"kind":"comparison","title":"Two runs","source":"https://example.org/demo","panels":[{"label":"Run 1","detail":"Packed the box."},{"label":"Run 2","detail":"Dropped the <box>."}]}
```

<!-- report-page-break -->

## Labour

```report-figure
{"kind":"bars","title":"Rates","unit":"%","source":"https://example.org/data","rows":[{"label":"All workers","value":5},{"label":"Younger workers","value":10}]}
```
"#;
        let inline = email(content);
        assert_eq!(inline.matches("class=\"report-figure\"").count(), 2);
        assert!(inline.contains("Dropped the &lt;box&gt;."));
        assert!(inline.contains("width=\"50%\""));
        assert!(!inline.contains("report-page-break"));
        assert!(report_html(content)
            .unwrap()
            .contains("<div class=\"report-page-break\">"));
        let plain = plain(content);
        assert!(plain.contains("Run 1 - Packed the box."));
        assert!(plain.contains("Younger workers - 10 %"));
        assert!(!plain.contains("report-figure"));
        let unsafe_source = content.replace("https://example.org/demo", "javascript:alert(1)");
        assert!(!email(&unsafe_source).contains("href=\"javascript:"));
        assert!(report("report.html", &unsafe_source).is_err());
    }

    #[test]
    fn renders_a_wide_architecture_flow_and_its_exception() {
        let source = r#"<!-- report-landscape -->

# Architecture diagrams

```report-figure
{"kind":"flow","title":"Request path","source":"https://example.org/design","illustrative":true,"entries":[{"label":"Intake","detail":"Accept the request."},{"label":"Identity","detail":"Check access."},{"label":"Plan","detail":"Build a typed request."},{"label":"Compile","detail":"Accept <approved> fields."},{"label":"Warehouse","detail":"Read aggregate counts."},{"label":"Answer","detail":"Return a cited result."}],"exception":{"from":4,"label":"Access denied","detail":"Stop before execution."}}
```
"#;
        let page = report_html(source).unwrap();
        assert!(page.contains("@page{size:letter landscape}"));
        assert!(page.contains("class=\"report-flow\""));
        assert!(page.contains("Accept &lt;approved&gt; fields."));
        assert!(page.contains("Access denied (from step 4)"));
        assert!(page.contains('→') && page.contains('←') && page.contains('↓'));
        let text = plain(source);
        assert!(text.contains("6. Answer - Return a cited result."));
        assert!(text.contains("Exception at step 4: Access denied - Stop before execution."));
        assert!(report_html(&source.replace("\"from\":4", "\"from\":7")).is_err());
    }

    #[test]
    fn illustrates_a_sourced_timeline_in_every_format() {
        let content = r#"# How a box is packed

Review [the demonstration][source] for the complete sequence.

```report-figure
{"kind":"timeline","title":"Packing sequence","source":"https://example.org/demo","illustrative":true,"entries":[{"label":"Grip","detail":"Hold the carton on both sides."},{"label":"Turn","detail":"Rotate towards the sealing station."}]}
```

[source]: https://example.org/full-demonstration
"#;
        for html in [email(content), report_html(content).unwrap()] {
            assert!(html.contains("<strong>Grip</strong>"));
            assert!(html.contains("<strong>Illustration</strong> based on the cited source."));
            assert!(html.contains("href=\"https://example.org/demo\""));
            assert!(html
                .contains("href=\"https://example.org/full-demonstration\">the demonstration</a>"));
            assert!(!html.contains("report-figure JSON"));
        }
        let plain = plain(content);
        assert!(plain.contains("1. Grip - Hold the carton on both sides."));
        assert!(plain.contains("Illustration based on the cited source."));
    }
}

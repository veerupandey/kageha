//! Native document text extraction. Office ZIP entries and output are bounded.
use std::{collections::{BTreeMap, BTreeSet}, io::{self, Read}, path::Path};
const MAX: usize = 1024 * 1024;
pub const EXTRACTOR_VERSION: &str = "native-v2";
pub const SUPPORTED_TEXT_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "json", "jsonl", "yaml", "yml", "toml", "sql", "log",
    "css", "rs", "py", "js", "ts", "tsx", "jsx", "go", "java", "c", "cpp", "h", "sh", "bash", "zsh",
];
pub const SUPPORTED_MARKUP_EXTENSIONS: &[&str] = &["html", "htm", "xml"];
pub const SUPPORTED_BINARY_EXTENSIONS: &[&str] = &["pdf", "docx", "pptx", "xlsx", "xlsm"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedSection { pub heading: String, pub location: Option<String>, pub text: String }

fn ext_lower(name: &str) -> Option<String> { Path::new(name).extension().and_then(|s| s.to_str()).map(str::to_ascii_lowercase) }
pub fn is_plain_text(name: &str) -> bool { ext_lower(name).is_some_and(|e| SUPPORTED_TEXT_EXTENSIONS.contains(&e.as_str())) }
pub fn is_markup_source(name: &str) -> bool { ext_lower(name).is_some_and(|e| SUPPORTED_MARKUP_EXTENSIONS.contains(&e.as_str())) }
pub fn is_editable_text(name: &str) -> bool { is_plain_text(name) || is_markup_source(name) }
pub fn is_binary_source(name: &str) -> bool { ext_lower(name).is_some_and(|e| SUPPORTED_BINARY_EXTENSIONS.contains(&e.as_str())) }
pub fn is_supported_source(name: &str) -> bool { is_editable_text(name) || is_binary_source(name) }
pub fn supported_extensions() -> Vec<&'static str> {
    SUPPORTED_TEXT_EXTENSIONS.iter().chain(SUPPORTED_MARKUP_EXTENSIONS).chain(SUPPORTED_BINARY_EXTENSIONS).copied().collect()
}

pub fn extract(path: &Path) -> io::Result<String> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let bytes = crate::file_snapshot(path, None, &kageha_core::contracts::execution::Control { cancelled: &cancel, deadline: None })?.bytes;
    extract_bytes(&bytes, path.extension().and_then(|s| s.to_str()).unwrap_or("txt"))
}

pub fn extract_sections_bytes(bytes: &[u8], suffix: &str) -> io::Result<Vec<ExtractedSection>> {
    if bytes.len() > crate::DOCUMENT_LIMIT { return Err(io::Error::other("Document exceeds 16 MiB")); }
    let suffix = suffix.to_ascii_lowercase();
    let plain = |text: String| vec![ExtractedSection { heading: String::new(), location: None, text }];
    let sections = match suffix.as_str() {
        "pdf" => {
            let text = pdf_extract::extract_text_from_mem(bytes)
                .map_err(|e| io::Error::other(format!("Invalid or unreadable PDF: {e}")))?;
            if text.len() > MAX { return Err(io::Error::other("Extracted text exceeds 1 MiB")); }
            if text.trim().is_empty() { return Err(io::Error::other("PDF text could not be extracted; an image-only PDF needs OCR")); }
            let pages: Vec<&str> = text.split('\u{000C}').collect();
            if pages.len() > 1 {
                pages.into_iter().enumerate().filter_map(|(i, p)| {
                    let t = p.trim();
                    (!t.is_empty()).then(|| ExtractedSection { heading: format!("Page {}", i + 1), location: Some(format!("page {}", i + 1)), text: t.into() })
                }).collect()
            } else { plain(text) }
        }
        "docx" | "pptx" | "xlsx" | "xlsm" => extract_office_sections(bytes, &suffix)?,
        "html" | "htm" => plain(html_text(bytes)?),
        "xml" => plain(xml_text(bytes)?),
        _ => plain(String::from_utf8(bytes.to_vec()).map_err(|_| io::Error::other("Unsupported binary document type"))?),
    };
    if sections.iter().map(|s| s.text.len()).sum::<usize>() > MAX { return Err(io::Error::other("Extracted text exceeds 1 MiB")); }
    if sections.is_empty() || sections.iter().all(|s| s.text.trim().is_empty()) { return Err(io::Error::other("Document contains no extractable text")); }
    Ok(sections)
}

pub fn extract_bytes(bytes: &[u8], suffix: &str) -> io::Result<String> {
    let sections = extract_sections_bytes(bytes, suffix)?;
    let is_sheet = matches!(suffix.to_ascii_lowercase().as_str(), "xlsx" | "xlsm");
    if sections.len() == 1 && !is_sheet { return Ok(sections.into_iter().next().unwrap().text); }
    let mut out = String::new();
    for (i, s) in sections.iter().enumerate() {
        if i > 0 { out.push('\n'); }
        if is_sheet && !s.heading.is_empty() { out.push_str(&s.heading); out.push('\n'); }
        out.push_str(&s.text);
        if !s.text.ends_with('\n') { out.push('\n'); }
    }
    if out.len() > MAX { return Err(io::Error::other("Extracted text exceeds 1 MiB")); }
    Ok(out)
}

fn extract_office_sections(bytes: &[u8], suffix: &str) -> io::Result<Vec<ExtractedSection>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(io::Error::other)?;
    if zip.len() > 10000 { return Err(io::Error::other("Too many Office entries")); }
    let mut names: Vec<String> = Vec::new();
    for name in zip.file_names() {
        let name = name.map_err(io::Error::other)?;
        let keep = match suffix {
            "docx" => name == "word/document.xml" || name.starts_with("word/header") || name.starts_with("word/footer"),
            "pptx" => name.starts_with("ppt/slides/slide") && name.ends_with(".xml"),
            _ => name == "xl/sharedStrings.xml" || (name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml")),
        };
        if keep { names.push(name.into_owned()); }
    }
    names.sort_by_key(|n| (n.chars().filter(char::is_ascii_digit).collect::<String>().parse::<u64>().unwrap_or(0), n.clone()));
    if let Some(pos) = names.iter().position(|n| n == "xl/sharedStrings.xml") { let s = names.remove(pos); names.insert(0, s); }
    let is_sheet = suffix == "xlsx" || suffix == "xlsm";
    let (sheet_names, date_1904, date_styles) = if is_sheet {
        let (m, d) = read_workbook_metadata(&mut zip);
        (m, d, read_excel_date_styles(&mut zip))
    } else { (BTreeMap::new(), false, BTreeSet::new()) };

    let (mut sections, mut total, mut text_total, mut shared, mut slide) = (Vec::new(), 0u64, 0usize, Vec::new(), 0usize);
    for name in names {
        let file = zip.by_name(&name).map_err(io::Error::other)?;
        if file.size() > (16 * 1024 * 1024u64).saturating_sub(total) { return Err(io::Error::other("Office content expands beyond 16 MiB")); }
        let mut buf = Vec::new();
        file.take(16 * 1024 * 1024 + 1 - total).read_to_end(&mut buf)?;
        total += buf.len() as u64;
        if total > 16 * 1024 * 1024 { return Err(io::Error::other("Office content expands beyond 16 MiB")); }
        if is_sheet && name == "xl/sharedStrings.xml" { shared = excel_strings(&buf)?; continue; }
        let (heading, location, text) = if is_sheet {
            let title = sheet_names.get(&name).cloned().unwrap_or(name);
            (title.clone(), Some(format!("sheet {title}")), excel_sheet_with_dates(&buf, &shared, &date_styles, date_1904)?)
        } else if suffix == "pptx" {
            slide += 1;
            (format!("Slide {slide}"), Some(format!("slide {slide}")), xml_text(&buf)?)
        } else { (String::new(), None, xml_text(&buf)?) };
        text_total += text.len();
        if text_total > MAX { return Err(io::Error::other("Extracted text exceeds 1 MiB")); }
        if !text.trim().is_empty() { sections.push(ExtractedSection { heading, location, text }); }
    }
    Ok(sections)
}
fn xml_text(bytes: &[u8]) -> io::Result<String> {
    use quick_xml::{events::Event, Reader};
    let mut reader = Reader::from_reader(bytes);
    let mut output = String::new();
    let mut hidden = 0;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref().eq_ignore_ascii_case(b"script")
                    || e.local_name().as_ref().eq_ignore_ascii_case(b"style")
                {
                    hidden += 1;
                }
            }
            Ok(Event::End(e)) => {
                if e.local_name().as_ref().eq_ignore_ascii_case(b"script")
                    || e.local_name().as_ref().eq_ignore_ascii_case(b"style")
                {
                    hidden = usize::saturating_sub(hidden, 1);
                }
                if matches!(
                    e.local_name().as_ref(),
                    b"p" | b"tr" | b"row" | b"div" | b"br"
                ) {
                    output.push('\n');
                }
            }
            Ok(Event::Text(e)) if hidden == 0 => {
                let decoded = e.decode().map_err(io::Error::other)?;
                output += &quick_xml::escape::unescape(&decoded).map_err(io::Error::other)?;
                output.push(' ');
            }
            Ok(Event::GeneralRef(e)) if hidden == 0 => {
                let reference = e.decode().map_err(io::Error::other)?;
                let escaped = format!("&{reference};");
                output += &quick_xml::escape::unescape(&escaped).map_err(io::Error::other)?;
            }
            Ok(Event::CData(e)) if hidden == 0 => {
                output += &e.decode().map_err(io::Error::other)?;
            }
            Ok(Event::Eof) => break,
            Err(_) => return Err(io::Error::other("Invalid document XML")),
            _ => {}
        }
        if output.len() > MAX {
            return Err(io::Error::other("Extracted text exceeds 1 MiB"));
        }
    }
    Ok(output)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xml_entities_and_hidden_text() {
        assert_eq!(
            xml_text(b"<root><p>Hello &amp; Rust</p><script>secret</script></root>")
                .unwrap()
                .trim(),
            "Hello  & Rust"
        );
    }
    #[test]
    fn invalid_xml_fails() {
        assert!(xml_text(b"<root><p></bad>").is_err());
    }
}

fn excel_strings(bytes: &[u8]) -> io::Result<Vec<String>> {
    use quick_xml::{events::Event, Reader};
    let mut reader = Reader::from_reader(bytes);
    let mut values = Vec::new();
    let mut inside = false;
    let mut text = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.local_name().as_ref() == b"si" => {
                inside = true;
                text.clear();
            }
            Ok(Event::End(e)) if e.local_name().as_ref() == b"si" => {
                inside = false;
                values.push(text.clone());
            }
            Ok(Event::Text(e)) if inside => text += &e.decode().map_err(io::Error::other)?,
            Ok(Event::GeneralRef(e)) if inside => {
                text += &quick_xml::escape::unescape(&format!(
                    "&{};",
                    e.decode().map_err(io::Error::other)?
                ))
                .map_err(io::Error::other)?;
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(io::Error::other(e)),
            _ => {}
        }
    }
    Ok(values)
}
fn read_zip_small(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str) -> Option<Vec<u8>> {
    let f = zip.by_name(name).ok()?;
    if f.size() > 2 * 1024 * 1024 { return None; }
    let mut b = Vec::new();
    f.take(2 * 1024 * 1024 + 1).read_to_end(&mut b).ok()?;
    (b.len() <= 2 * 1024 * 1024).then_some(b)
}

fn xml_attr(e: &quick_xml::events::BytesStart<'_>, key: &[u8], local: bool) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        let hit = if local { a.key.local_name().as_ref() == key } else { a.key.as_ref() == key };
        hit.then(|| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.into_owned())).flatten()
    })
}

fn read_workbook_metadata(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>) -> (BTreeMap<String, String>, bool) {
    use quick_xml::{events::Event, Reader};
    let mut rels = BTreeMap::new();
    if let Some(bytes) = read_zip_small(zip, "xl/_rels/workbook.xml.rels") {
        let mut r = Reader::from_reader(bytes.as_slice());
        while let Ok(ev) = r.read_event() {
            match ev {
                Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"Relationship" => {
                    if let (Some(id), Some(t)) = (xml_attr(&e, b"Id", false), xml_attr(&e, b"Target", false)) {
                        let t = t.trim_start_matches('/');
                        rels.insert(id, if t.starts_with("xl/") { t.into() } else { format!("xl/{t}") });
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    let (mut sheets, mut date_1904) = (BTreeMap::new(), false);
    if let Some(bytes) = read_zip_small(zip, "xl/workbook.xml") {
        let mut r = Reader::from_reader(bytes.as_slice());
        while let Ok(ev) = r.read_event() {
            match ev {
                Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"workbookPr" => {
                    date_1904 = xml_attr(&e, b"date1904", false).is_some_and(|v| matches!(v.as_str(), "1" | "true" | "TRUE"));
                }
                Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"sheet" => {
                    if let (Some(n), Some(rid)) = (xml_attr(&e, b"name", false), xml_attr(&e, b"id", true)) {
                        if let Some(p) = rels.get(&rid) { sheets.insert(p.clone(), n); }
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    (sheets, date_1904)
}

fn is_excel_date_format(code: &str) -> bool {
    let (mut cleaned, mut q, mut b) = (String::new(), false, false);
    for ch in code.chars() {
        if ch == '"' { q = !q; } else if !q && ch == '[' { b = true; } else if !q && ch == ']' { b = false; }
        else if !q && !b { cleaned.push(ch.to_ascii_lowercase()); }
    }
    !cleaned.contains('$') && !cleaned.contains('%') && !cleaned.contains('#') && (cleaned.contains('y') || cleaned.contains('d'))
}

fn read_excel_date_styles(zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>) -> BTreeSet<usize> {
    use quick_xml::{events::Event, Reader};
    let (mut custom, mut xfs) = (BTreeSet::new(), BTreeSet::new());
    let Some(bytes) = read_zip_small(zip, "xl/styles.xml") else { return xfs; };
    let (mut r, mut in_xfs, mut idx) = (Reader::from_reader(bytes.as_slice()), false, 0usize);
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) if e.local_name().as_ref() == b"cellXfs" => in_xfs = true,
            Event::End(e) if e.local_name().as_ref() == b"cellXfs" => in_xfs = false,
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"numFmt" => {
                if let (Some(id), Some(c)) = (xml_attr(&e, b"numFmtId", false).and_then(|v| v.parse::<u32>().ok()), xml_attr(&e, b"formatCode", false)) {
                    if is_excel_date_format(&c) { custom.insert(id); }
                }
            }
            Event::Start(e) | Event::Empty(e) if in_xfs && e.local_name().as_ref() == b"xf" => {
                if let Some(id) = xml_attr(&e, b"numFmtId", false).and_then(|v| v.parse::<u32>().ok()) {
                    if (14..=22).contains(&id) || (45..=47).contains(&id) || custom.contains(&id) { xfs.insert(idx); }
                }
                idx += 1;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    xfs
}

fn format_excel_serial_date(serial: f64, date_1904: bool) -> Option<String> {
    if !serial.is_finite() || !(0.0..=2_958_465.0).contains(&serial) { return None; }
    let d0 = serial.floor() as i64;
    let z = d0 - if date_1904 { 24_107 } else if d0 >= 60 { 25_569 } else { 25_568 } + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    Some(format!("{:04}-{m:02}-{d:02}", (yoe as i64) + era * 400 + i64::from(m <= 2)))
}

fn excel_sheet_with_dates(bytes: &[u8], shared: &[String], date_styles: &BTreeSet<usize>, date_1904: bool) -> io::Result<String> {
    use quick_xml::{events::Event, Reader};
    let (mut reader, mut out) = (Reader::from_reader(bytes), String::new());
    let (mut cell, mut val, mut kind, mut style, mut cap) = (String::new(), String::new(), String::new(), None, false);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.local_name().as_ref() == b"c" => {
                cell = xml_attr(&e, b"r", false).unwrap_or_default();
                kind = xml_attr(&e, b"t", false).unwrap_or_default();
                style = xml_attr(&e, b"s", false).and_then(|v| v.parse::<usize>().ok());
                val.clear();
            }
            Ok(Event::Start(e)) if matches!(e.local_name().as_ref(), b"v" | b"t") => cap = true,
            Ok(Event::End(e)) if matches!(e.local_name().as_ref(), b"v" | b"t") => cap = false,
            Ok(Event::Text(e)) if cap => val += &e.decode().map_err(io::Error::other)?,
            Ok(Event::GeneralRef(e)) if cap => val += &quick_xml::escape::unescape(&format!("&{};", e.decode().map_err(io::Error::other)?)).map_err(io::Error::other)?,
            Ok(Event::End(e)) if e.local_name().as_ref() == b"c" => {
                let owned;
                let text: &str = if kind == "s" {
                    shared.get(val.parse::<usize>().map_err(io::Error::other)?).ok_or_else(|| io::Error::other("Invalid spreadsheet shared string"))?
                } else if kind == "b" {
                    if val == "1" { "TRUE" } else { "FALSE" }
                } else if (kind.is_empty() || kind == "n") && style.is_some_and(|s| date_styles.contains(&s)) {
                    if let Some(f) = val.parse::<f64>().ok().and_then(|n| format_excel_serial_date(n, date_1904)) { owned = f; &owned } else { &val }
                } else { &val };
                if !text.is_empty() { out += &format!("{cell}: {text}\n"); }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(io::Error::other(e)),
            _ => {}
        }
        if out.len() > MAX { return Err(io::Error::other("Spreadsheet text exceeds 1 MiB")); }
    }
    Ok(out)
}
#[cfg(test)]
mod spreadsheet_tests {
    use super::*;
    #[test]
    fn resolves_shared_and_inline_cells() {
        let shared = excel_strings(b"<sst><si><t>Rust &amp; tools</t></si></sst>").unwrap();
        let result=excel_sheet_with_dates(b"<worksheet><row><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\"><v>42</v></c></row></worksheet>",&shared,&BTreeSet::new(),false).unwrap();
        assert_eq!(result, "A1: Rust & tools\nB1: 42\n");
    }
    #[test]
    fn resolves_workbook_sheet_names_and_excel_serial_dates() {
        use std::io::Write;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("xl/workbook.xml", opts).unwrap();
            zip.write_all(br#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Q4 Revenue" sheetId="1" r:id="rId1"/></sheets></workbook>"#).unwrap();
            zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
            zip.write_all(br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#).unwrap();
            zip.start_file("xl/styles.xml", opts).unwrap();
            zip.write_all(br#"<styleSheet><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14"/></cellXfs></styleSheet>"#).unwrap();
            zip.start_file("xl/sharedStrings.xml", opts).unwrap();
            zip.write_all(br#"<sst><si><t>Launch</t></si></sst>"#).unwrap();
            zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            // Serial 45658 = 2025-01-01 in 1900 date system.
            zip.write_all(br#"<worksheet><row><c r="A1" t="s"><v>0</v></c><c r="B1" s="1"><v>45658</v></c></row></worksheet>"#).unwrap();
            zip.finish().unwrap();
        }
        let sections = extract_sections_bytes(cursor.get_ref(), "xlsx").unwrap();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].heading, "Q4 Revenue");
        assert_eq!(sections[0].location.as_deref(), Some("sheet Q4 Revenue"));
        assert!(sections[0].text.contains("A1: Launch"));
        assert!(sections[0].text.contains("B1: 2025-01-01"));
    }
    #[test]
    fn prepares_binary_office_and_marks_unextractable_pdf_explicitly() {
        use std::io::Write;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("word/document.xml", opts).unwrap();
            zip.write_all(b"<w:document><w:body><w:p><w:r><w:t>Architecture overview for Kageha</w:t></w:r></w:p></w:body></w:document>").unwrap();
            zip.finish().unwrap();
        }
        let docx = crate::knowledge::prepare_source(
            "spec.docx",
            cursor.get_ref(),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "hierarchical",
        )
        .unwrap();
        assert_eq!(docx.index_status, "indexed");
        assert_eq!(docx.chunks.len(), 1);
        assert!(docx.chunks[0].text.contains("Architecture overview"));

        let bad_pdf = crate::knowledge::prepare_source(
            "scan.pdf",
            b"%PDF-1.4\n%%EOF",
            "application/pdf",
            "fixed",
        )
        .unwrap();
        assert_eq!(bad_pdf.index_status, "failed");
        assert!(bad_pdf.extraction_error.is_some());
        assert!(bad_pdf.chunks.is_empty());
    }
}

#[cfg(test)]
mod html_tests {
    use super::*;
    #[test]
    fn accepts_html_void_tags_and_named_entities() {
        let text=html_text(b"<html><body><input name=x><br><p>Browser&nbsp;control</p><SCRIPT>if (a < b && x > y) hidden</SCRIPT>A & B</body></html>").unwrap();
        assert!(text.contains("Browser"));
        assert!(text.contains("control"));
        assert!(!text.contains("hidden"));
    }
}

fn html_text(bytes: &[u8]) -> io::Result<String> {
    let source = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    let lower = source.to_ascii_lowercase();
    let mut output = String::new();
    let mut at = 0;
    let append = |out: &mut String, text: &str| {
        let mut rest = text;
        while let Some(amp) = rest.find('&') {
            out.push_str(&rest[..amp]);
            let tail = &rest[amp..];
            if let Some(end) = tail.as_bytes().iter().take(33).position(|b| *b == b';') {
                if let Ok(value) = quick_xml::escape::unescape(&tail[..=end]) {
                    out.push_str(&value);
                    rest = &tail[end + 1..];
                    continue;
                }
            }
            out.push('&');
            rest = &tail[1..];
        }
        out.push_str(rest);
    };
    while at < source.len() {
        let next = source[at..]
            .find('<')
            .map(|i| at + i)
            .unwrap_or(source.len());
        append(&mut output, &source[at..next]);
        if output.len() > MAX {
            return Err(io::Error::other("HTML text exceeds 1 MiB"));
        }
        if next == source.len() {
            break;
        }
        if source[next..].starts_with("<!--") {
            at = source[next + 4..]
                .find("-->")
                .map(|i| next + 4 + i + 3)
                .unwrap_or(source.len());
            continue;
        }
        let mut end = next + 1;
        let mut quote = 0;
        while end < source.len() {
            let b = source.as_bytes()[end];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'\'' || b == b'"' {
                quote = b;
            } else if b == b'>' {
                break;
            }
            end += 1;
        }
        if end == source.len() {
            append(&mut output, &source[next..]);
            break;
        }
        let raw = lower[next + 1..end].trim();
        let tag = raw
            .trim_start_matches('/')
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if !tag
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'!')
        {
            output.push('<');
            at = next + 1;
            continue;
        }
        if !raw.starts_with('/') && matches!(tag, "script" | "style") {
            at = lower[end + 1..]
                .find(&format!("</{tag}"))
                .map(|i| end + 1 + i)
                .unwrap_or(source.len());
            continue;
        }
        if matches!(tag, "br" | "p" | "div" | "tr" | "li" | "h1" | "h2" | "h3") {
            output.push('\n');
        } else {
            output.push(' ');
        }
        at = end + 1;
    }
    if output.len() > MAX {
        return Err(io::Error::other("HTML text exceeds 1 MiB"));
    }
    Ok(output)
}

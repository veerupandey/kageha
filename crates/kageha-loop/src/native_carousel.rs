//! Deterministic typesetting for private 4:5 carousels.
use crate::{native_media, ui_uploads, webui::Database};
use fontdue::{Font, FontSettings};
use image::{DynamicImage, Rgb, RgbImage};
use kageha_contracts::execution::Control;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Cursor},
    sync::OnceLock,
};

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 1350;
const MARGIN: i32 = 80;
const COLUMN: i32 = WIDTH as i32 - 2 * MARGIN;
const FOREST: Rgb<u8> = Rgb([20, 46, 36]);
const CREAM: Rgb<u8> = Rgb([247, 243, 231]);
const SAGE: Rgb<u8> = Rgb([229, 236, 214]);
const LIME: Rgb<u8> = Rgb([215, 229, 155]);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    concept: String,
    caption: String,
    #[serde(default)]
    sources: Vec<String>,
    slides: Vec<Slide>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Layout {
    Cover,
    Step,
    Closing,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Slide {
    number: usize,
    label: String,
    headline: String,
    body: String,
    alt_text: String,
    asset: Option<String>,
    layout: Layout,
}

struct Photo {
    image: DynamicImage,
    sha256: String,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn text(value: &str, name: &str, limit: usize, multiline: bool) -> io::Result<()> {
    if value.trim().is_empty() || value.chars().count() > limit || value.chars().any(|c|
        c.is_control() && !(multiline && c == '\n') || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
    {
        return Err(invalid(format!("Use 1–{limit} printable characters for {name}")));
    }
    Ok(())
}

impl Manifest {
    fn read(bytes: &[u8]) -> io::Result<Self> {
        let manifest: Self = serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))?;
        text(&manifest.concept, "the concept", 320, false)?;
        text(&manifest.caption, "the caption", 2200, true)?;
        if !(2..=10).contains(&manifest.slides.len()) {
            return Err(invalid("A carousel needs between 2 and 10 slides"));
        }
        if manifest.sources.len() > 20
            || manifest.sources.iter().any(|source| {
                source.len() > 2048
                    || url::Url::parse(source).ok().is_none_or(|url| {
                        !matches!(url.scheme(), "http" | "https")
                            || !url.username().is_empty()
                            || url.password().is_some()
                    })
            })
        {
            return Err(invalid("Use at most 20 public HTTP or HTTPS source links"));
        }
        for (index, slide) in manifest.slides.iter().enumerate() {
            if slide.number != index + 1 {
                return Err(invalid("Number slides in order starting at 1"));
            }
            text(&slide.label, "the slide label", 44, false)?;
            text(&slide.headline, "the slide headline", 110, true)?;
            text(&slide.body, "the slide body", 420, true)?;
            text(&slide.alt_text, "the slide alt text", 320, false)?;
            if let Some(asset) = &slide.asset {
                text(asset, "the photo name", 128, false)?;
            }
        }
        Ok(manifest)
    }

    fn companion(&self) -> String {
        let mut text = format!("# Caption\n\n{}\n\n## Slide alt text\n\n", self.caption);
        for slide in &self.slides {
            text.push_str(&format!("{}. {}\n", slide.number, slide.alt_text));
        }
        if !self.sources.is_empty() {
            text.push_str("\n## Sources\n\n");
            for source in &self.sources {
                text.push_str(&format!("- <{source}>\n"));
            }
        }
        text
    }
}

pub(crate) fn fonts() -> io::Result<&'static [Font; 2]> {
    static FONTS: OnceLock<Result<[Font; 2], &'static str>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            Ok([
                Font::from_bytes(
                    include_bytes!("../assets/carousel/SourceSerif4-Regular.ttf") as &[u8],
                    FontSettings::default(),
                )?,
                Font::from_bytes(
                    include_bytes!("../assets/carousel/SourceSans3-Regular.ttf") as &[u8],
                    FontSettings::default(),
                )?,
            ])
        })
        .as_ref()
        .map_err(|error| io::Error::other(*error))
}

fn measure(font: &Font, line: &str, size: f32) -> f32 {
    let mut previous = None;
    let mut width = 0.0;
    for ch in line.chars() {
        width += previous
            .and_then(|p| font.horizontal_kern(p, ch, size))
            .unwrap_or(0.0)
            + font.metrics(ch, size).advance_width;
        previous = Some(ch);
    }
    width
}

fn wrap(font: &Font, text: &str, size: f32, width: i32) -> Option<Vec<String>> {
    let mut result = Vec::new();
    for source in text.lines() {
        let mut line = String::new();
        for word in source.split_whitespace() {
            if measure(font, word, size) > width as f32 {
                return None;
            }
            let next = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if measure(font, &next, size) > width as f32 {
                result.push(std::mem::replace(&mut line, word.to_owned()));
            } else {
                line = next;
            }
        }
        result.push(line);
    }
    Some(result)
}

fn draw_line(
    canvas: &mut RgbImage,
    font: &Font,
    text: &str,
    x: i32,
    baseline: i32,
    size: f32,
    color: Rgb<u8>,
) -> io::Result<()> {
    let mut pen = x as f32;
    let mut previous = None;
    for ch in text.chars() {
        pen += previous
            .and_then(|p| font.horizontal_kern(p, ch, size))
            .unwrap_or(0.0);
        let (glyph, positions) = font.rasterize(ch, size);
        if glyph.width > 0 && glyph.height > 0 {
            let left = pen.round() as i32 + glyph.xmin;
            let top = baseline - glyph.ymin - glyph.height as i32;
            if left < MARGIN - 6
                || top < 0
                || left + glyph.width as i32 > canvas.width() as i32 - MARGIN + 6
                || top + glyph.height as i32 > canvas.height() as i32
            {
                return Err(invalid("A glyph would be clipped. Shorten the slide copy"));
            }
            for (dy, row) in positions.chunks_exact(glyph.width).enumerate() {
                for (dx, alpha) in row.iter().copied().enumerate() {
                    if alpha == 0 {
                        continue;
                    }
                    let pixel =
                        canvas.get_pixel_mut(left as u32 + dx as u32, top as u32 + dy as u32);
                    blend(pixel, color, alpha);
                }
            }
        }
        pen += glyph.advance_width;
        previous = Some(ch);
    }
    Ok(())
}

fn blend(pixel: &mut Rgb<u8>, color: Rgb<u8>, alpha: u8) {
    let alpha = u32::from(alpha);
    for channel in 0..3 {
        pixel[channel] =
            ((u32::from(pixel[channel]) * (255 - alpha) + u32::from(color[channel]) * alpha + 127)
                / 255) as u8;
    }
}

pub(crate) fn block(
    canvas: &mut RgbImage,
    font: &Font,
    text: &str,
    top: i32,
    color: Rgb<u8>,
    size_range: std::ops::RangeInclusive<u32>,
    max_lines: usize,
) -> io::Result<i32> {
    if text
        .chars()
        .any(|ch| !ch.is_whitespace() && !font.has_glyph(ch))
    {
        return Err(invalid(
            "A slide uses characters the bundled fonts cannot render",
        ));
    }
    for point in size_range.rev().step_by(2) {
        let size = point as f32;
        let Some(lines) =
            wrap(font, text, size, canvas.width() as i32 - 2 * MARGIN - 8)
                .filter(|lines| lines.len() <= max_lines)
        else {
            continue;
        };
        let metrics = font
            .horizontal_line_metrics(size)
            .ok_or_else(|| io::Error::other("Missing font metrics"))?;
        let advance = (metrics.new_line_size * 1.08).ceil() as i32;
        let baseline = top + metrics.ascent.ceil() as i32;
        let bottom = baseline + (lines.len() as i32 - 1) * advance - metrics.descent.floor() as i32;
        if bottom > canvas.height() as i32 - 120 {
            return Err(invalid("The slide copy would leave the safe area"));
        }
        for (index, line) in lines.iter().enumerate() {
            draw_line(
                canvas,
                font,
                line,
                MARGIN + 4,
                baseline + index as i32 * advance,
                size,
                color,
            )?;
        }
        return Ok(bottom);
    }
    Err(invalid(
        "The slide copy will not fit at a readable size. Shorten the copy",
    ))
}

fn rule(canvas: &mut RgbImage, y: u32, color: Rgb<u8>) {
    for x in MARGIN as u32..WIDTH - MARGIN as u32 {
        canvas.put_pixel(x, y, color);
        canvas.put_pixel(x, y + 1, color);
    }
}

fn render(slide: &Slide, total: usize, photo: Option<&Photo>) -> io::Result<(Vec<u8>, Value)> {
    let [serif, sans] = fonts()?;
    let (background, text, accent) = match slide.layout {
        Layout::Cover | Layout::Closing => (FOREST, CREAM, LIME),
        Layout::Step if slide.number % 2 == 0 => (CREAM, FOREST, FOREST),
        Layout::Step => (SAGE, FOREST, FOREST),
    };
    let mut canvas = RgbImage::from_pixel(WIDTH, HEIGHT, background);
    block(&mut canvas, sans, &slide.label, 65, accent, 28..=28, 1)?;
    let page = format!("{}/{total}", slide.number);
    let page_x = WIDTH as i32 - MARGIN - 4 - measure(sans, &page, 28.0).ceil() as i32;
    if measure(sans, &slide.label, 28.0) + MARGIN as f32 + 36.0 > page_x as f32 {
        return Err(invalid(
            "Shorten the slide label to keep the page number clear",
        ));
    }
    let page_baseline = 65 + sans.horizontal_line_metrics(28.0).unwrap().ascent.ceil() as i32;
    draw_line(
        &mut canvas,
        sans,
        &page,
        page_x,
        page_baseline,
        28.0,
        accent,
    )?;
    rule(&mut canvas, 126, accent);
    let (title_top, title_size, body_size) = if photo.is_some() {
        (178, 58..=96, 40..=56)
    } else {
        (274, 66..=114, 44..=68)
    };
    let title_bottom = block(
        &mut canvas,
        serif,
        &slide.headline,
        title_top,
        text,
        title_size,
        3,
    )?;
    let body_top = if photo.is_some() {
        title_bottom + 26
    } else {
        (title_bottom + 86).max(540)
    };
    let body_bottom = block(
        &mut canvas,
        sans,
        &slide.body,
        body_top,
        text,
        body_size,
        if photo.is_some() { 3 } else { 8 },
    )?;
    let mut photo_proof = Value::Null;
    if let Some(photo) = photo {
        let top = (body_bottom + 40).max(515) as u32;
        let height = 1228u32.saturating_sub(top);
        if height < 420 {
            return Err(invalid(
                "Shorten the copy to leave enough room for the full photograph",
            ));
        }
        let placed = photo
            .image
            .resize(COLUMN as u32, height, image::imageops::FilterType::Lanczos3)
            .into_rgba8();
        let x = (WIDTH - placed.width()) / 2;
        let y = top + (height - placed.height()) / 2;
        for (dx, dy, &image::Rgba([r, g, b, alpha])) in placed.enumerate_pixels() {
            blend(canvas.get_pixel_mut(x + dx, y + dy), Rgb([r, g, b]), alpha);
        }
        photo_proof = json!({"source_sha256":photo.sha256,"box":[x,y,placed.width(),placed.height()],"fit":"contain"});
    }
    rule(&mut canvas, 1268, accent);
    let mut png = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(canvas)
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    Ok((png.into_inner(), photo_proof))
}

fn snapshot(
    db: &Database,
    chat: &str,
    path: &str,
    max_bytes: u64,
    control: &Control<'_>,
) -> io::Result<kageha_workspace::Snapshot> {
    let (source, metadata) = ui_uploads::pinned(db, chat, path)?;
    if metadata["bytes"]
        .as_u64()
        .is_none_or(|bytes| bytes > max_bytes)
    {
        return Err(invalid(
            "The registered carousel input exceeds its size limit",
        ));
    }
    kageha_workspace::file_snapshot(&source, metadata["sha256"].as_str(), control)
        .map_err(io::Error::other)
}

pub(crate) fn export(
    db: &Database,
    chat: &str,
    turn: &str,
    call: &Value,
    control: &Control<'_>,
) -> io::Result<Value> {
    let args = &call["arguments"];
    let path = args["manifest_path"]
        .as_str()
        .ok_or_else(|| invalid("Supply the registered manifest path"))?;
    let manifest_file = snapshot(db, chat, path, 128 * 1024, control)?;
    let manifest = Manifest::read(&manifest_file.bytes)?;
    let required: BTreeSet<&str> = manifest
        .slides
        .iter()
        .filter_map(|slide| slide.asset.as_deref())
        .collect();
    let mut photos = BTreeMap::new();
    let mut decoded_bytes = 0;
    for input in args["photos"].as_array().into_iter().flatten() {
        let name = input["name"]
            .as_str()
            .ok_or_else(|| invalid("Supply a photo name"))?;
        let path = input["path"]
            .as_str()
            .ok_or_else(|| invalid("Supply a registered photo path"))?;
        if !required.contains(name) || photos.contains_key(name) {
            return Err(invalid(
                "Provide one registered path for each photo named in the manifest",
            ));
        }
        let saved = snapshot(db, chat, path, 16 * 1024 * 1024, control)?;
        let (decoded, _) = native_media::decode_image(&saved.bytes)?;
        decoded_bytes += decoded.as_bytes().len();
        if decoded_bytes > 96 * 1024 * 1024 {
            return Err(invalid(
                "Use smaller photo inputs. Together they exceed the 96 MiB decoded limit",
            ));
        }
        photos.insert(
            name,
            Photo {
                image: decoded,
                sha256: saved.sha256,
            },
        );
    }
    if photos.len() != required.len() {
        return Err(invalid(
            "A photo named in the manifest has no registered path",
        ));
    }

    let mut rendered = Vec::with_capacity(manifest.slides.len());
    for slide in &manifest.slides {
        control.check()?;
        let photo = slide.asset.as_deref().and_then(|name| photos.get(name));
        rendered.push(
            render(slide, manifest.slides.len(), photo)
                .map_err(|error| invalid(format!("Slide {}. {error}", slide.number)))?,
        );
    }
    control.check()?;
    let photo_scope: BTreeMap<_, _> = photos
        .iter()
        .map(|(name, photo)| (*name, &photo.sha256))
        .collect();
    let scope = json!({"manifest_sha256":manifest_file.sha256,"photos":photo_scope});
    crate::ui_effects::run(db, turn, call, &scope, || {
        let companion = manifest.companion();
        let names: Vec<_> = manifest
            .slides
            .iter()
            .map(|slide| format!("slide-{:02}.png", slide.number))
            .collect();
        let mut items: Vec<_> = names
            .iter()
            .zip(&rendered)
            .map(|(name, (png, _))| (name.as_str(), png.as_slice()))
            .collect();
        items.push(("carousel-caption.md", companion.as_bytes()));
        let mut stored = native_media::artifact_batch(db, chat, turn, &items)?;
        let caption = stored
            .pop()
            .ok_or_else(|| io::Error::other("Missing stored caption"))?;
        let slides: Vec<_> = stored
            .into_iter()
            .zip(manifest.slides.iter().zip(rendered))
            .map(|(mut saved, (slide, (_, photo)))| {
                saved["number"] = json!(slide.number);
                saved["width"] = json!(WIDTH);
                saved["height"] = json!(HEIGHT);
                saved["photo"] = photo;
                saved
            })
            .collect();
        Ok(json!({"slides":slides,"caption_file":caption,"manifest_sha256":manifest_file.sha256}))
    })
}

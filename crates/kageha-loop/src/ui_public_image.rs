//! Reuse bytes declared for an exact product on a public storefront.
use crate::{ui_workspace, webui::Database};
use kageha_contracts::execution::Control;
use kageha_integrations::{get_public_https, public_https_url, PublicHttpsResponse};
use reqwest::Url;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, io, sync::LazyLock};

const PAGE_LIMIT: usize = 4 * 1024 * 1024;
const PAGE_TYPES: &str = "text/html, application/xhtml+xml";
const IMAGE_TYPES: &str = "image/png, image/jpeg, image/webp";
static PRODUCT_SCRIPTS: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse(r#"script[type="application/ld+json"]"#).unwrap());
static LABELED_IMAGES: LazyLock<Selector> = LazyLock::new(|| Selector::parse("img[alt]").unwrap());
static PRODUCT_LINKS: LazyLock<Selector> = LazyLock::new(|| Selector::parse("a[href]").unwrap());

pub(crate) fn retrieve(
    db: &Database,
    chat: &str,
    turn: &str,
    call: &Value,
    control: &Control<'_>,
) -> io::Result<Value> {
    let args = &call["arguments"];
    let product_url = args["product_url"]
        .as_str()
        .ok_or_else(|| io::Error::other("Provide the public storefront page URL"))?;
    let product_name = args["expected_product"]
        .as_str()
        .ok_or_else(|| io::Error::other("Provide the exact product name on the storefront"))?;
    let expected_sku = args
        .get("expected_sku")
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| io::Error::other("Provide the exact storefront SKU as text"))
        })
        .transpose()?;
    let expected_subject = args
        .get("expected_image_subject")
        .map(|value| {
            value.as_str().ok_or_else(|| {
                io::Error::other("Provide the exact storefront image subject as text")
            })
        })
        .transpose()?;
    let image = verify_public_image(
        product_url,
        product_name,
        args["observed_image_label"].as_str(),
        expected_sku,
        expected_subject,
        |url, accept, limit| get_public_https(url, accept, limit, control),
    )?;
    control.check()?;
    register(db, chat, turn, call, product_name, image)
}

fn register(
    db: &Database,
    chat: &str,
    turn: &str,
    call: &Value,
    product_name: &str,
    image: ProductImage,
) -> io::Result<Value> {
    let hash = format!("{:x}", Sha256::digest(&image.bytes));
    let mut provenance = json!({
        "product_name":product_name.trim(),
        "product_page":image.page_url,
        "discovered_from":image.listing_url,
        "observed_image_url":image.observed_url,
        "image_url":image.image_url,
        "match":image.matched_by,
        "observed_image_label":image.observed_label,
        "sha256":hash
    });
    if let Some(sku) = &image.sku {
        provenance["sku"] = json!(sku);
    }
    if let Some(link) = &image.product_link {
        provenance["observed_product_link"] = json!(link);
    }
    if let Some(subject) = &image.subject {
        provenance["image_subject"] = json!(subject);
    }
    crate::ui_effects::run(db, turn, call, &provenance, || {
        let workspace = ui_workspace::open_for_chat(db, chat)?;
        let path = format!("outputs/official-product-{hash}.{}", image.extension);
        let change = workspace
            .write(&path, &image.bytes)
            .map_err(io::Error::other)?;
        let artifact = ui_workspace::register_changes(db, chat, turn, &[change])?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::other("Could not register the product image"))?;
        Ok(json!({
            "path":artifact,"artifact_path":artifact,"workspace_path":path,
            "sha256":hash,"bytes":image.bytes.len(),"content_type":image.content_type,
            "width":image.width,"height":image.height,"provenance":provenance,
            "next":"For attachment-only work, return this verified artifact_path and cite provenance.product_page. Use view_image before a visual edit or when inspection was requested."
        }))
    })
}

struct ProductImage {
    page_url: String,
    listing_url: Option<String>,
    observed_url: String,
    image_url: String,
    matched_by: &'static str,
    observed_label: Option<String>,
    sku: Option<String>,
    product_link: Option<String>,
    subject: Option<String>,
    bytes: Vec<u8>,
    content_type: String,
    extension: &'static str,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy)]
struct ProductQuery<'a> {
    name: &'a str,
    label: Option<&'a str>,
    sku: Option<&'a str>,
    subject: Option<&'a str>,
}

struct PageImage {
    url: String,
    matched_by: &'static str,
    label: Option<String>,
    product_link: Option<String>,
}

fn storefront(url: &Url) -> &str {
    let host = url.domain().unwrap_or("");
    host.strip_prefix("www.").unwrap_or(host)
}

pub(crate) fn valid_image_subject(subject: &str) -> bool {
    subject.len() <= 48
        && subject.split(' ').count() <= 4
        && subject.split(' ').all(|word| {
            !word.is_empty() && word.bytes().all(|character| character.is_ascii_lowercase())
        })
}

fn verify_public_image(
    product_url: &str,
    product_name: &str,
    observed_label: Option<&str>,
    expected_sku: Option<&str>,
    expected_subject: Option<&str>,
    mut fetch: impl FnMut(&str, &str, usize) -> io::Result<PublicHttpsResponse>,
) -> io::Result<ProductImage> {
    let requested = public_https_url(product_url)?;
    if product_name.chars().count() > 200 || product_name.chars().any(char::is_control) {
        return Err(io::Error::other(
            "Provide a bounded exact storefront product name",
        ));
    }
    let target = normalize_name(product_name);
    if target.is_empty() {
        return Err(io::Error::other(
            "Provide the exact storefront product name",
        ));
    }
    if expected_sku.is_some_and(|sku| {
        sku.trim().is_empty() || sku.chars().count() > 80 || sku.chars().any(char::is_control)
    }) {
        return Err(io::Error::other("Provide a bounded exact storefront SKU"));
    }
    if expected_subject.is_some_and(|subject| !valid_image_subject(subject)) {
        return Err(io::Error::other(
            "Use one to four lowercase words for the exact storefront image subject",
        ));
    }
    let observed_label = observed_label.map(str::trim);
    if let Some(label) = observed_label {
        if label.is_empty() || label.chars().count() > 240 || label.chars().any(char::is_control) {
            return Err(io::Error::other(
                "Provide the bounded observed label verbatim",
            ));
        }
        let normalized = normalize_name(label);
        if !target.split_whitespace().all(|word| {
            normalized
                .split_whitespace()
                .any(|label_word| label_word == word)
        }) {
            return Err(io::Error::other(
                "The observed label must name the exact product",
            ));
        }
        if expected_subject.is_some_and(|subject| !alt_describes_subject(label, &target, subject)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The observed image label does not identify the requested subject",
            ));
        }
    }
    let query = ProductQuery {
        name: &target,
        label: observed_label,
        sku: expected_sku,
        subject: expected_subject,
    };
    let mut load_page = |url: &str| {
        let page = fetch(url, PAGE_TYPES, PAGE_LIMIT)?;
        check_storefront_page(&requested, &page)?;
        Ok::<_, io::Error>(page)
    };
    let mut page = load_page(requested.as_str())?;
    let html = Html::parse_document(&String::from_utf8_lossy(&page.bytes));
    let mut listing_url = None;
    let observed = match page_image(&html, &page.url, query) {
        Ok(image) => image,
        Err(error)
            if error.kind() == io::ErrorKind::InvalidData
                || (query.label.is_some() || query.sku.is_some() || query.subject.is_some())
                    && error.kind() != io::ErrorKind::NotFound =>
        {
            return Err(error);
        }
        Err(error) => {
            let detail = exact_product_link(&html, &page.url, &target)?.ok_or(error)?;
            listing_url = Some(page.url.to_string());
            page = load_page(&detail)?;
            let detail_html = Html::parse_document(&String::from_utf8_lossy(&page.bytes));
            page_image(&detail_html, &page.url, query)?
        }
    };
    let asset = fetch(&observed.url, IMAGE_TYPES, crate::ui_uploads::MAX_BYTES)?;
    let (extension, width, height) = checked_dimensions(&asset.content_type, &asset.bytes)?;
    Ok(ProductImage {
        page_url: page.url.to_string(),
        listing_url,
        observed_url: observed.url,
        image_url: asset.url.to_string(),
        matched_by: observed.matched_by,
        observed_label: observed.label,
        sku: query.sku.map(str::to_owned),
        product_link: observed.product_link,
        subject: query.subject.map(str::to_owned),
        bytes: asset.bytes,
        content_type: asset.content_type,
        extension,
        width,
        height,
    })
}

fn check_storefront_page(requested: &Url, page: &PublicHttpsResponse) -> io::Result<()> {
    if storefront(requested) != storefront(&page.url) {
        return Err(io::Error::other(
            "Product page redirected to another storefront. Use the verified storefront URL.",
        ));
    }
    if !matches!(
        page.content_type.as_str(),
        "text/html" | "application/xhtml+xml"
    ) {
        return Err(io::Error::other(
            "The storefront URL did not provide an HTML page",
        ));
    }
    Ok(())
}

fn normalize_name(text: &str) -> String {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn phrase_position(text: &str, phrase: &str) -> Option<usize> {
    text.match_indices(phrase).find_map(|(start, _)| {
        let bytes = text.as_bytes();
        let end = start + phrase.len();
        ((start == 0 || bytes[start - 1] == b' ') && (end == bytes.len() || bytes[end] == b' '))
            .then_some(start)
    })
}

fn alt_describes_subject(alt: &str, title: &str, subject: &str) -> bool {
    let label = normalize_name(alt);
    if label == title {
        return phrase_position(&label, subject).is_some();
    }
    // The same product title can preface captions for several images. Its
    // words alone do not identify the subject of a longer caption.
    let mut description = label.as_str();
    while let Some(start) = phrase_position(description, title) {
        if phrase_position(&description[..start], subject).is_some() {
            return true;
        }
        description = &description[start + title.len()..];
    }
    phrase_position(description, subject).is_some()
}

fn page_image(html: &Html, base: &Url, query: ProductQuery<'_>) -> io::Result<PageImage> {
    if let Some(subject) = query.subject {
        if query.label.is_none() && query.sku.is_none() {
            return subject_only_image(html, base, query, subject);
        }
        let (url, matched_by) = observed_image(html, base, query)?;
        let label = subject_label(html, base, query, &url, subject)?;
        return Ok(PageImage {
            url,
            matched_by,
            label: Some(label),
            product_link: None,
        });
    }
    match observed_image(html, base, query) {
        Ok((url, matched_by)) => Ok(PageImage {
            url,
            matched_by,
            label: query.label.map(str::to_owned),
            product_link: None,
        }),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && query.label.is_none()
                && query.sku.is_none() =>
        {
            linked_descriptive_image(html, base, query)?.ok_or(error)
        }
        Err(error) => Err(error),
    }
}

fn subject_only_image(
    html: &Html,
    base: &Url,
    query: ProductQuery<'_>,
    subject: &str,
) -> io::Result<PageImage> {
    let mut image = linked_descriptive_image(html, base, query)?;
    let declared = declared_images(html, base, query);
    for (url, alt) in subject_images(html, base, query, subject) {
        let matched_by = if declared.contains(&url) {
            "schema_org_product_image"
        } else if normalize_name(alt) == query.name {
            "exact_image_alt"
        } else {
            continue;
        };
        if let Some(current) = &image {
            if current.url != url || current.label.as_deref() != Some(alt) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Several storefront images identify the requested product and subject",
                ));
            }
        } else {
            image = Some(PageImage {
                url,
                matched_by,
                label: Some(alt.to_owned()),
                product_link: None,
            });
        }
    }
    image.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "The storefront did not label an exact product image for the requested subject",
        )
    })
}

fn subject_label(
    html: &Html,
    base: &Url,
    query: ProductQuery<'_>,
    url: &str,
    subject: &str,
) -> io::Result<String> {
    let mut labels = BTreeSet::new();
    for (source, alt) in subject_images(html, base, query, subject) {
        if source == url {
            labels.insert(alt);
            if labels.len() > 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Several storefront image labels identify the requested subject",
                ));
            }
        }
    }
    labels.into_iter().next().map(str::to_owned).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "The exact product image does not have a storefront label for the requested subject",
        )
    })
}

fn subject_images<'a>(
    html: &'a Html,
    base: &'a Url,
    query: ProductQuery<'a>,
    subject: &'a str,
) -> impl Iterator<Item = (String, &'a str)> + 'a {
    html.select(&LABELED_IMAGES).filter_map(move |node| {
        let alt = node.value().attr("alt").filter(|alt| {
            alt.chars().count() <= 240
                && !alt.chars().any(char::is_control)
                && query.label.is_none_or(|requested| alt.trim() == requested)
                && alt_describes_subject(alt, query.name, subject)
        })?;
        visible_product_context(node).then_some(())?;
        Some((labeled_image_url(base, node)?, alt))
    })
}

fn observed_image(
    html: &Html,
    base: &Url,
    query: ProductQuery<'_>,
) -> io::Result<(String, &'static str)> {
    // An explicit label can identify a color or other variant while Product
    // metadata for the shared title points to a different default image.
    if query.label.is_none() || query.sku.is_some() {
        let declared = unique_image(declared_images(html, base, query))?;
        if query.sku.is_some() {
            let image = declared.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "The storefront did not identify an image for the exact product and SKU",
                )
            })?;
            if query.label.is_some() {
                let labeled =
                    labeled_image(html, base, query)?.ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound,
                    "The storefront did not identify an image with the exact observed label")
                    })?;
                if labeled != image {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "The exact storefront SKU image did not match the observed label",
                    ));
                }
            }
            return Ok((image, "schema_org_product_sku"));
        }
        if let Some(image) = declared {
            return Ok((image, "schema_org_product_image"));
        }
    }
    labeled_image(html, base, query)?
        .map(|image| {
            (
                image,
                if query.label.is_some() {
                    "observed_image_alt"
                } else {
                    "exact_image_alt"
                },
            )
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                if query.label.is_some() {
                    "The storefront did not identify an image with the exact observed label"
                } else {
                    "The storefront did not identify an image for this exact product"
                },
            )
        })
}

fn declared_images(html: &Html, base: &Url, query: ProductQuery<'_>) -> BTreeSet<String> {
    let mut images = BTreeSet::new();
    for script in html.select(&PRODUCT_SCRIPTS) {
        if let Ok(node) = serde_json::from_str::<Value>(&script.inner_html()) {
            collect_product_images(&node, query, base, false, &mut images);
        }
    }
    images
}

fn labeled_image(html: &Html, base: &Url, query: ProductQuery<'_>) -> io::Result<Option<String>> {
    let labeled = html
        .select(&LABELED_IMAGES)
        .filter(|node| {
            node.value()
                .attr("alt")
                .is_some_and(|alt| match query.label {
                    Some(label) => alt.trim() == label,
                    None => normalize_name(alt) == query.name,
                })
        })
        .filter_map(|node| labeled_image_url(base, node))
        .collect();
    unique_image(labeled)
}

fn labeled_image_url(base: &Url, node: ElementRef<'_>) -> Option<String> {
    ["data-original", "data-src", "src"]
        .iter()
        .filter_map(|attr| node.value().attr(attr))
        .find_map(|raw| image_url(base, raw))
}

fn linked_descriptive_image(
    html: &Html,
    base: &Url,
    query: ProductQuery<'_>,
) -> io::Result<Option<PageImage>> {
    let title = query.name;
    let Some((first_word, rest)) = title.split_once(' ') else {
        return Ok(None);
    };
    let brand = storefront(base).split('.').next().filter(|domain| {
        !domain.is_empty() && domain.bytes().all(|byte| byte.is_ascii_alphanumeric())
    });
    let short_title = brand
        .filter(|domain| *domain == first_word)
        .filter(|_| rest.split_whitespace().count() >= 2)
        .map(|_| rest);
    let prefix = format!("{title} ");
    let branded_title = brand
        .filter(|domain| *domain != first_word)
        .map(|domain| format!("{domain} {title}"));
    let mut image = None;
    let mut positions = Vec::new();
    for node in html.select(&LABELED_IMAGES) {
        let Some(alt) = node.value().attr("alt").filter(|text| {
            if text.chars().count() > 240 || text.chars().any(char::is_control) {
                return false;
            }
            let label = normalize_name(text);
            let description = label.strip_prefix(&prefix).or_else(|| {
                let equivalent_title = branded_title
                    .as_deref()
                    .or(query.subject.and(short_title))?;
                let suffix = label.strip_prefix(equivalent_title)?;
                if suffix.is_empty() {
                    Some(suffix)
                } else {
                    suffix.strip_prefix(' ')
                }
            });
            description.is_some_and(|text| {
                query
                    .subject
                    .is_none_or(|subject| phrase_position(text, subject).is_some())
            })
        }) else {
            continue;
        };
        let Some(url) = labeled_image_url(base, node) else {
            continue;
        };
        if !visible_product_context(node) {
            continue;
        }
        let candidate = (url, alt);
        if image.as_ref().is_some_and(|prior| prior != &candidate) || positions.len() >= 24 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Several storefront image labels or assets match this product title",
            ));
        }
        image = Some(candidate);
        positions.push(node);
    }
    let Some((url, alt)) = image else {
        return Ok(None);
    };

    // A descriptive alt can extend a title into another variant. Require a separate
    // exact product link in the same nearby content, and reject conflicting links.
    let mut product_link = None;
    let mut links = Vec::new();
    for link in html.select(&PRODUCT_LINKS) {
        let name = normalize_name(&link.text().collect::<Vec<_>>().join(" "));
        if (name != title && short_title != Some(name.as_str())) || !visible_product_context(link) {
            continue;
        }
        let Some(destination) = descriptive_product_link(base, link)? else {
            continue;
        };
        if product_link
            .as_ref()
            .is_some_and(|prior| prior != &destination)
            || links.len() >= 24
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Several storefront links identify different products with this title",
            ));
        }
        product_link = Some(destination);
        links.push(link);
    }
    let Some(product_link) = product_link else {
        return Ok(None);
    };

    // A homepage can expose the packshot in its hero and the matching store card
    // next to it under main. The document root does not establish proximity.
    let adjacent = positions.into_iter().any(|position| {
        element_context(position)
            .take(7)
            .filter(|scope| {
                matches!(
                    scope.value().name(),
                    "a" | "article" | "figure" | "li" | "main" | "section"
                )
            })
            .any(|scope| {
                links.iter().copied().any(|link| {
                    element_context(link)
                        .take(7)
                        .any(|ancestor| scope.id() == ancestor.id())
                })
            })
    });
    Ok(adjacent.then(|| PageImage {
        url,
        matched_by: "linked_descriptive_image_alt",
        label: Some(alt.to_owned()),
        product_link: Some(product_link),
    }))
}

fn element_context(element: ElementRef<'_>) -> impl Iterator<Item = ElementRef<'_>> {
    std::iter::once(element).chain(element.ancestors().filter_map(ElementRef::wrap))
}

fn visible_product_context(element: ElementRef<'_>) -> bool {
    element_context(element).all(|ancestor| {
        let node = ancestor.value();
        !matches!(
            node.name(),
            "nav" | "header" | "footer" | "aside" | "template" | "noscript"
        ) && node.attr("hidden").is_none()
            && node.attr("inert").is_none()
            && !node
                .attr("aria-hidden")
                .is_some_and(|hidden| hidden.trim().eq_ignore_ascii_case("true"))
    })
}

fn descriptive_product_link(base: &Url, link: ElementRef<'_>) -> io::Result<Option<String>> {
    let Some(mut target) = link
        .value()
        .attr("href")
        .and_then(|href| public_link(base, href))
    else {
        return Ok(None);
    };
    target.set_fragment(None);
    if target.origin() != base.origin() || target.path() == base.path() {
        return Ok(None);
    }
    let Some(segments) = target.path_segments() else {
        return Ok(None);
    };
    let segments = segments.filter(|part| !part.is_empty());
    if segments.clone().map(str::to_ascii_lowercase).any(|part| {
        part.contains('%')
            || matches!(
                part.as_str(),
                "cart" | "basket" | "checkout" | "account" | "login" | "search"
            )
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The matching storefront link does not identify a product page",
        ));
    }
    Ok((segments.count() >= 2).then(|| target.to_string()))
}

fn exact_product_link(html: &Html, base: &Url, target: &str) -> io::Result<Option<String>> {
    let mut listing = base.clone();
    listing.set_fragment(None);
    let links: BTreeSet<_> = html
        .select(&PRODUCT_LINKS)
        .filter(|link| {
            link.value()
                .attr("aria-label")
                .is_some_and(|label| normalize_name(label) == target)
                || normalize_name(&link.text().collect::<Vec<_>>().join(" ")) == target
        })
        .filter_map(|link| {
            let mut url = public_link(base, link.value().attr("href")?)?;
            url.set_fragment(None);
            (url != listing && storefront(&url) == storefront(base)).then(|| url.to_string())
        })
        .collect();
    if links.len() > 1 {
        return Err(io::Error::other(
            "Several storefront pages link to this exact name. Provide the specific product page.",
        ));
    }
    Ok(links.into_iter().next())
}

fn unique_image(images: BTreeSet<String>) -> io::Result<Option<String>> {
    if images.len() > 1 {
        return Err(io::Error::other(
            "Several storefront images match this product. Choose a more specific product listing.",
        ));
    }
    Ok(images.into_iter().next())
}

fn image_url(base: &Url, raw: &str) -> Option<String> {
    public_link(base, raw).map(|url| url.to_string())
}

fn public_link(base: &Url, raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 4096 || raw.chars().any(char::is_control) {
        return None;
    }
    let url = base.join(raw).ok()?;
    public_https_url(url.as_str()).ok()
}

fn has_schema_type(value: &Value, kind: &str) -> bool {
    match value {
        Value::String(name) => name.rsplit(['/', '#', ':']).next() == Some(kind),
        Value::Array(types) => types.iter().any(|value| has_schema_type(value, kind)),
        _ => false,
    }
}

fn first_product_image(value: &Value, base: &Url) -> Option<String> {
    match value {
        Value::String(raw) => image_url(base, raw),
        Value::Array(images) => images
            .iter()
            .find_map(|image| first_product_image(image, base)),
        Value::Object(_) => ["contentUrl", "url"]
            .iter()
            .filter_map(|key| value.get(key))
            .find_map(|image| first_product_image(image, base)),
        _ => None,
    }
}

fn collect_product_images(
    value: &Value,
    query: ProductQuery<'_>,
    base: &Url,
    exact_variant_parent: bool,
    images: &mut BTreeSet<String>,
) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| {
            collect_product_images(item, query, base, exact_variant_parent, images)
        }),
        Value::Object(_) => {
            let product = has_schema_type(&value["@type"], "Product");
            let same_name = value["name"]
                .as_str()
                .is_some_and(|name| normalize_name(name) == query.name);
            let matches = match query.sku {
                Some(sku) => {
                    (same_name || exact_variant_parent) && value["sku"].as_str() == Some(sku)
                }
                None => same_name,
            };
            if product && matches {
                if let Some(image) = first_product_image(&value["image"], base) {
                    images.insert(image);
                }
            }
            for key in [
                "@graph",
                "mainEntity",
                "itemListElement",
                "item",
                "hasVariant",
            ] {
                if let Some(child) = value.get(key) {
                    // Only hasVariant establishes membership in the exact-title product family.
                    let exact_variant_parent = query.sku.is_some()
                        && key == "hasVariant"
                        && same_name
                        && (product || has_schema_type(&value["@type"], "ProductGroup"));
                    collect_product_images(child, query, base, exact_variant_parent, images);
                }
            }
        }
        _ => {}
    }
}

fn checked_dimensions(content_type: &str, bytes: &[u8]) -> io::Result<(&'static str, u32, u32)> {
    use image::ImageFormat;
    if bytes.is_empty() || bytes.len() > crate::ui_uploads::MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "Product photo must contain 1 byte to 16 MiB",
        ));
    }
    let (format, extension) = match content_type {
        "image/png" => (ImageFormat::Png, "png"),
        "image/jpeg" => (ImageFormat::Jpeg, "jpg"),
        "image/webp" => (ImageFormat::WebP, "webp"),
        _ => {
            return Err(io::Error::other(
                "The declared product photo must be PNG, JPEG, or WebP",
            ))
        }
    };
    if image::guess_format(bytes).ok() != Some(format) {
        return Err(io::Error::other(
            "The product photo bytes do not match the server's image type",
        ));
    }
    let mut reader = image::ImageReader::with_format(io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| {
        io::Error::other("The declared product photo could not be decoded within the image limits")
    })?;
    Ok((extension, image.width(), image.height()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audited_session_tests::{Fixture, CHAT};

    fn reply(url: &str, content_type: &str, bytes: impl Into<Vec<u8>>) -> PublicHttpsResponse {
        PublicHttpsResponse {
            url: public_https_url(url).unwrap(),
            content_type: content_type.into(),
            bytes: bytes.into(),
        }
    }

    fn photo() -> Vec<u8> {
        color_photo([2, 134, 51])
    }

    fn color_photo(rgb: [u8; 3]) -> Vec<u8> {
        let mut out = io::Cursor::new(Vec::new());
        let photo = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            2,
            3,
            image::Rgb(rgb),
        ));
        photo.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn exact_product_prefers_its_declaration_and_saves_the_original_bytes() {
        let page = r#"<html><script type="application/ld+json">
        {"@graph":[
          {"@type":"Product","name":"Ceremonial Tin 20g","image":"/wrong.png"},
          {"@type":["Thing","https://schema.org/Product"],"name":"Ceremonial Tin 40g",
           "image":[{"contentUrl":"//cdn.example.com/tin40.png"},"/back.png"]},
          {"@type":"Product","name":"Ceremonial Tin 80g","image":"/large.png"}]}
        </script><img alt="Ceremonial Tin 40g" src="/ad.png"></html>"#;
        let bytes = photo();
        let asked = "https://shop.example.com/products/tin40";
        let mut calls = Vec::new();
        let found = verify_public_image(asked, "CEREMONIAL TIN 40G", None, None, None, |url, accept, limit| {
            calls.push((url.to_owned(), limit));
            Ok(if accept == PAGE_TYPES {
                reply(
                    "https://www.shop.example.com/products/tin40",
                    "text/html",
                    page.as_bytes(),
                )
            } else {
                reply(
                    "https://images.example.com/tin40.png",
                    "image/png",
                    bytes.clone(),
                )
            })
        })
        .unwrap();
        assert_eq!(
            calls,
            [
                (asked.to_owned(), PAGE_LIMIT),
                (
                    "https://cdn.example.com/tin40.png".to_owned(),
                    crate::ui_uploads::MAX_BYTES
                )
            ]
        );
        assert_eq!((found.width, found.height), (2, 3));
        assert_eq!(found.bytes, bytes);
        assert_eq!(found.matched_by, "schema_org_product_image");
        let fixture = Fixture::new();
        let call = json!({"name":"retrieve_storefront_image","id":"official-tool","arguments":{"product_url":asked,"expected_product":"CEREMONIAL TIN 40G"}});
        let stored = register(
            &fixture.db,
            CHAT,
            &fixture.turn,
            &call,
            "CEREMONIAL TIN 40G",
            found,
        )
        .unwrap();
        assert_eq!(
            stored["provenance"]["product_page"],
            "https://www.shop.example.com/products/tin40"
        );
        assert_eq!(
            stored["provenance"]["observed_image_url"],
            "https://cdn.example.com/tin40.png"
        );
        assert_eq!(
            stored["provenance"]["image_url"],
            "https://images.example.com/tin40.png"
        );
        assert_eq!(stored["provenance"]["sha256"], stored["sha256"]);
        let (local, metadata) =
            crate::ui_uploads::pinned(&fixture.db, CHAT, stored["path"].as_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(local).unwrap(), bytes);
        assert_eq!(metadata["sha256"], stored["sha256"]);
        let row: String = fixture
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT path FROM ui_turn_artifacts WHERE chat_id=? AND turn_id=?",
                rusqlite::params![CHAT, fixture.turn],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored["artifact_path"], row);
    }

    #[test]
    fn exact_homepage_image_labels_supply_a_fallback_without_guessing_variants() {
        let url = public_https_url("https://shop.example.com/").unwrap();
        let find = |html: &Html, name| {
            observed_image(html, &url, ProductQuery { name, label: None, sku: None, subject: None })
        };
        let page = r#"<img alt="Ceremonial Tin 20g" src="/wrong.png">
          <img alt="Ceremonial Tin 40g" src="data:image/png;base64,abc" data-src="/tin40.png">
          <img alt="Ceremonial Tin 40g" src="/tin40.png">
          <img alt="Ceremonial Tin 80g" src="/large.png">"#;
        let listing = Html::parse_document(page);
        assert_eq!(
            find(&listing, "ceremonial tin 40g").unwrap(),
            (
                "https://shop.example.com/tin40.png".into(),
                "exact_image_alt"
            )
        );
        assert!(find(&listing, "ceremonial tin").is_err());
        let page = format!("{page}<img alt=\"Ceremonial Tin 40g\" src=\"/another.png\">");
        let ambiguous = Html::parse_document(&page);
        assert!(find(&ambiguous, "ceremonial tin 40g")
            .unwrap_err()
            .to_string()
            .contains("Several"));
    }

    #[test]
    fn official_listing_follows_one_exact_product_link_and_uses_its_original_photo() {
        let url = "https://shop.example.com/collections/matcha";
        let detail = "https://shop.example.com/products/signature";
        let image = "https://cdn.example.com/signature.png";
        let listing = r#"<a href="/products/classic">Classic Ceremonial</a>
          <a href="https://reseller.example.com/products/signature">Signature Ceremonial</a>
          <a href="/products/signature#details"><span>Signature</span> <span>Ceremonial</span></a>
          <a href="/products/signature" aria-label="Signature Ceremonial">View product</a>
          <img alt="Signature Ceremonial" src="/listing-front.png">
          <img alt="Signature Ceremonial" src="/listing-back.png">"#;
        let product = r#"<script type="application/ld+json">{
          "@type":"Product","name":"Signature Ceremonial","image":"https://cdn.example.com/signature.png"
        }</script>"#;
        let bytes = photo();
        let mut requests = Vec::new();
        let verified =
            verify_public_image(url, "Signature Ceremonial", None, None, None, |target, accept, _| {
                requests.push(target.to_owned());
                Ok(match (target, accept) {
                    (target, PAGE_TYPES) if target == url => {
                        reply(url, "text/html", listing.as_bytes())
                    }
                    (target, PAGE_TYPES) if target == detail => {
                        reply(detail, "text/html", product.as_bytes())
                    }
                    (target, IMAGE_TYPES) if target == image => {
                        reply(image, "image/png", bytes.clone())
                    }
                    _ => panic!("Unexpected request for {target}"),
                })
            })
            .unwrap();
        assert_eq!(requests, [url, detail, image]);
        assert_eq!(verified.page_url, detail);
        assert_eq!(verified.listing_url.as_deref(), Some(url));
        assert_eq!(verified.matched_by, "schema_org_product_image");
        assert_eq!(verified.bytes, bytes);
    }

    #[test]
    fn listing_does_not_pick_between_exact_links_or_follow_another_storefront() {
        let url = "https://shop.example.com/";
        let detail = "https://shop.example.com/products/signature";
        for listing in [
            r#"<a href="/products/20">Signature Ceremonial</a>
               <a href="/products/40">Signature Ceremonial</a>"#,
            r#"<a href="https://reseller.example.com/products/signature">Signature Ceremonial</a>
               <a href="/products/signature">Signature Ceremonial XL</a>"#,
        ] {
            let result = verify_public_image(url, "Signature Ceremonial", None, None, None, |next, _, _| {
                assert_eq!(next, url);
                Ok(reply(url, "text/html", listing.as_bytes()))
            });
            assert!(result.is_err());
        }
        for redirect in [false, true] {
            let result = verify_public_image(url, "Signature Ceremonial", None, None, None, |next, _, _| {
                Ok(match next {
                    next if next == url => reply(
                        url,
                        "text/html",
                        br#"<a href="/products/signature">Signature Ceremonial</a>"#.as_slice(),
                    ),
                    next if next == detail => reply(
                        if redirect {
                            "https://reseller.example.com/item"
                        } else {
                            detail
                        },
                        "text/html",
                        br#"<a href="/third">Signature Ceremonial</a>
                            <img alt="Classic Ceremonial" src="/wrong.png">"#
                            .as_slice(),
                    ),
                    _ => panic!("Unexpected request for {next}"),
                })
            });
            assert!(result.is_err());
        }
    }

    #[test]
    fn unsupported_or_mislabeled_payloads_fail_before_registration() {
        let valid = photo();
        assert!(checked_dimensions("image/png", &valid[..16]).is_err());
        assert!(checked_dimensions("image/jpeg", &valid).is_err());
        assert!(checked_dimensions("image/svg+xml", b"<svg/>").is_err());
        assert!(checked_dimensions("text/html", &valid).is_err());
        assert_eq!(
            checked_dimensions("image/png", &valid).unwrap(),
            ("png", 2, 3)
        );
    }

    #[test]
    fn an_observed_descriptive_label_must_name_the_product_and_match_the_page() {
        let url = "https://shop.example.com/";
        let page = r#"<img alt="Signature Ceremonial tea tin beside a whisked bowl" src="/matching.png">
          <img alt="Classic Ceremonial tea tin beside a whisked bowl" src="/other.png">"#;
        let find = |label| {
            verify_public_image(url, "Signature Ceremonial", label, None, None, |next, accept, _| {
                Ok(if accept == PAGE_TYPES {
                    reply(url, "text/html", page.as_bytes())
                } else {
                    assert!(next.ends_with("/matching.png"));
                    reply(next, "image/png", photo())
                })
            })
        };
        assert!(find(None).is_err());
        assert!(find(Some("Classic Ceremonial tea tin beside a whisked bowl")).is_err());
        assert!(find(Some("Signature Ceremonial tea tin")).is_err());
        let label = "Signature Ceremonial tea tin beside a whisked bowl";
        let found = find(Some(label)).unwrap();
        assert_eq!(found.matched_by, "observed_image_alt");
        assert_eq!(found.observed_label.as_deref(), Some(label));
    }

    #[test]
    fn an_explicit_color_label_overrides_the_default_product_image() {
        let page_url = "https://shop.example.com/products/field-notebook";
        let blue_url = "https://shop.example.com/navy.png";
        let label = "Field Notebook in Navy, front view";
        let page = r#"<script type="application/ld+json">
          {"@type":"Product","name":"Field Notebook","image":"/red.png"}
        </script><img alt="Field Notebook in Red, front view" src="/red.png">
        <img alt="Field Notebook in Navy, front view" src="/navy.png">"#;
        let blue_bytes = color_photo([10, 25, 110]);
        let mut requests = Vec::new();
        let found =
            verify_public_image(page_url, "Field Notebook", Some(label), None, None, |url, accept, _| {
                requests.push(url.to_owned());
                Ok(if accept == PAGE_TYPES {
                    reply(page_url, "text/html", page.as_bytes())
                } else if url == blue_url {
                    reply(url, "image/png", blue_bytes.clone())
                } else {
                    reply(url, "image/png", color_photo([120, 25, 10]))
                })
            })
            .unwrap();
        assert_eq!(requests, [page_url, blue_url]);
        assert_eq!(found.bytes, blue_bytes);
        assert_eq!(found.observed_label.as_deref(), Some(label));
        assert_eq!(found.matched_by, "observed_image_alt");

        let fixture = Fixture::new();
        let call = json!({"name":"retrieve_storefront_image","id":"navy-tool","arguments":{
            "product_url":page_url,"expected_product":"Field Notebook","observed_image_label":label
        }});
        let artifact = register(
            &fixture.db,
            CHAT,
            &fixture.turn,
            &call,
            "Field Notebook",
            found,
        )
        .unwrap();
        assert_eq!(artifact["provenance"]["observed_image_label"], label);
        assert_eq!(artifact["provenance"]["observed_image_url"], blue_url);
        assert_eq!(
            artifact["sha256"],
            format!("{:x}", Sha256::digest(&blue_bytes))
        );
    }

    #[test]
    fn an_explicit_color_label_remains_required_on_the_detail_page() {
        let listing = "https://shop.example.com/collections/notebooks";
        let detail = "https://shop.example.com/products/field-notebook";
        let blue_url = "https://shop.example.com/navy.png";
        let label = "Field Notebook in Navy, front view";
        let link = r#"<a href="/products/field-notebook">Field Notebook</a>"#;
        let schema = r#"<script type="application/ld+json">
          {"@type":"Product","name":"Field Notebook","image":"/red.png"}
        </script>"#;
        let navy = format!(r#"<img alt="{label}" src="/navy.png">"#);
        let duplicate = format!(r#"<img alt="{label}" src="/different.png">"#);

        for (listing_html, detail_html, expected_requests, succeeds) in [
            (
                link.to_owned(),
                format!("{schema}{navy}"),
                vec![listing, detail, blue_url],
                true,
            ),
            (
                link.to_owned(),
                schema.to_owned(),
                vec![listing, detail],
                false,
            ),
            (
                format!("{link}{navy}{duplicate}"),
                format!("{schema}{navy}"),
                vec![listing],
                false,
            ),
        ] {
            let mut requests = Vec::new();
            let result =
                verify_public_image(listing, "Field Notebook", Some(label), None, None, |url, _, _| {
                    requests.push(url.to_owned());
                    Ok(match url {
                        url if url == listing => {
                            reply(listing, "text/html", listing_html.as_bytes())
                        }
                        url if url == detail => reply(detail, "text/html", detail_html.as_bytes()),
                        _ => reply(url, "image/png", photo()),
                    })
                });
            assert_eq!(requests, expected_requests);
            assert_eq!(result.is_ok(), succeeds);
            if let Ok(found) = result {
                assert_eq!(found.listing_url.as_deref(), Some(listing));
                assert_eq!(found.page_url, detail);
                assert_eq!(found.observed_label.as_deref(), Some(label));
            }
        }
    }

    #[test]
    fn a_sku_selects_the_exact_product_group_variant_and_records_its_provenance() {
        let listing = "https://shop.example.com/collections/notebooks";
        let detail = "https://shop.example.com/products/field-notebook";
        let blue_url = "https://shop.example.com/navy.png";
        let label = "Field Notebook in Navy, front view";
        let listing_html = r#"<a href="/products/field-notebook">Field Notebook</a>
          <img alt="Field Notebook" src="/red.png">"#;
        let detail_html = r#"<script type="application/ld+json">{"@graph":[
          {"@type":"Product","name":"Field Notebook","image":"/red.png"},
          {"@type":"ProductGroup","name":"Field Notebook","hasVariant":[
            {"@type":"Product","name":"Field Notebook in Red","sku":"NB-11","image":"/red.png"},
            {"@type":"Product","name":"Field Notebook in Navy","sku":"NB-12","image":"/navy.png"}
          ]}]}</script><img alt="Field Notebook in Navy, front view" src="/navy.png">"#;
        let original = color_photo([10, 25, 110]);
        let mut requests = Vec::new();
        let found = verify_public_image(
            listing,
            "Field Notebook",
            Some(label),
            Some("NB-12"),
            None,
            |url, _, _| {
                requests.push(url.to_owned());
                Ok(match url {
                    url if url == listing => reply(listing, "text/html", listing_html.as_bytes()),
                    url if url == detail => reply(detail, "text/html", detail_html.as_bytes()),
                    url if url == blue_url => reply(blue_url, "image/png", original.clone()),
                    _ => panic!("Unexpected asset for exact SKU: {url}"),
                })
            },
        )
        .unwrap();
        assert_eq!(requests, [listing, detail, blue_url]);
        assert_eq!(found.bytes, original);

        let fixture = Fixture::new();
        let call = json!({"name":"retrieve_storefront_image","id":"variant-tool","arguments":{
            "product_url":listing,"expected_product":"Field Notebook","expected_sku":"NB-12","observed_image_label":label
        }});
        let result = register(
            &fixture.db,
            CHAT,
            &fixture.turn,
            &call,
            "Field Notebook",
            found,
        )
        .unwrap();
        assert_eq!(result["provenance"]["match"], "schema_org_product_sku");
        assert_eq!(result["provenance"]["sku"], "NB-12");
        assert_eq!(result["provenance"]["observed_image_label"], label);
        assert_eq!(result["provenance"]["product_page"], detail);
        assert_eq!(result["provenance"]["discovered_from"], listing);
        assert_eq!(result["provenance"]["observed_image_url"], blue_url);
        assert_eq!(result["sha256"], format!("{:x}", Sha256::digest(&original)));
    }

    #[test]
    fn a_sku_never_uses_a_default_alt_unrelated_product_or_conflicting_declaration() {
        let page_url = "https://shop.example.com/products/field-notebook";
        let default =
            r#"{"@type":"Product","name":"Field Notebook","sku":"NB-11","image":"/red.png"}"#;
        let exact =
            r#"{"@type":"Product","name":"Field Notebook","sku":"NB-12","image":"/navy.png"}"#;
        let unrelated = r#"{"@type":"ProductGroup","name":"Field Notebook Case","hasVariant":[
          {"@type":"Product","name":"Red case","sku":"NB-12","image":"/case.png"}]}"#;
        let nested = r#"{"@type":"ProductGroup","name":"Field Notebook","item":[
          {"@type":"Product","name":"Red case","sku":"NB-12","image":"/case.png"}]}"#;
        let conflict =
            r#"{"@type":"Product","name":"Field Notebook","sku":"NB-12","image":"/other.png"}"#;
        let label = "Field Notebook in Navy, front view";
        let alt = format!(r#"<img alt="{label}" src="/visual-without-sku.png">"#);

        for (declarations, observed_label, sku) in [
            (default.to_owned(), None, "NB-12"),
            (default.to_owned(), Some(label), "NB-12"),
            (format!("{default},{unrelated}"), None, "NB-12"),
            (format!("{default},{nested}"), None, "NB-12"),
            (exact.to_owned(), None, "nb-12"),
            (format!("{exact},{conflict}"), None, "NB-12"),
            (exact.to_owned(), Some(label), "NB-12"),
        ] {
            let html =
                format!(r#"<script type="application/ld+json">[{declarations}]</script>{alt}"#);
            let failure = verify_public_image(
                page_url,
                "Field Notebook",
                observed_label,
                Some(sku), None,
                |url, accept, _| {
                    assert_eq!(url, page_url);
                    assert_eq!(
                        accept, PAGE_TYPES,
                        "Unverified SKU must never download an asset"
                    );
                    Ok(reply(page_url, "text/html", html.as_bytes()))
                },
            );
            assert!(failure.is_err(), "{declarations}");
        }

        for invalid in ["", " ", "NB-12\n", &"x".repeat(81)] {
            assert!(verify_public_image(
                page_url,
                "Field Notebook",
                None,
                Some(invalid), None,
                |_, _, _| { panic!("Invalid SKU must fail before fetching") }
            )
            .is_err());
        }

        let valid = Html::parse_document(&format!(
            r#"<script type="application/ld+json">{exact}</script>"#
        ));
        let query = ProductQuery {
            name: "field notebook",
            label: None,
            sku: Some("NB-12"),
            subject: None,
        };
        assert_eq!(
            observed_image(&valid, &public_https_url(page_url).unwrap(), query).unwrap(),
            (
                "https://shop.example.com/navy.png".into(),
                "schema_org_product_sku"
            )
        );
    }

    #[test]
    fn homepage_title_finds_one_packshot_with_a_nearby_exact_product_link() {
        let home = "https://kageha.ca/";
        let detail = "https://kageha.ca/products/signature-ceremonial-matcha";
        let picture = "https://kageha.ca/assets/signature-packshot.png";
        let alt = "Kageha Signature Ceremonial matcha tin beside a whisked bowl";
        let page = r#"<main>
          <section><div><img alt="Kageha Signature Ceremonial matcha tin beside a whisked bowl" src="/assets/signature-packshot.png"></div></section>
          <section><div><article><div><div>
            <a href="/products/signature-ceremonial-matcha"><span>Signature</span> <span>Ceremonial</span></a>
            <a href="/products/signature-ceremonial-matcha">Shop this tea</a>
            <a href="/products/signature-ceremonial-matcha">Explore</a>
          </div></div></article></div></section>
        </main>"#;
        let bytes = photo();
        for title in ["Kageha Signature Ceremonial", "Signature Ceremonial"] {
            let mut requests = Vec::new();
            let image = verify_public_image(home, title, None, None, None, |url, accept, _| {
                requests.push(url.to_owned());
                match (url, accept) {
                    (url, PAGE_TYPES) if url == home => {
                        Ok(reply(home, "text/html", page.as_bytes()))
                    }
                    (url, IMAGE_TYPES) if url == picture => {
                        Ok(reply(picture, "image/png", bytes.clone()))
                    }
                    _ => panic!("Homepage evidence must not fetch any other URL: {url}"),
                }
            })
            .unwrap();
            assert_eq!(requests, [home, picture]);
            assert_eq!(image.bytes, bytes);
            let fixture = Fixture::new();
            let call = json!({"name":"retrieve_storefront_image","id":"linked-title","arguments":{
                "product_url":home,"expected_product":title
            }});
            let receipt = register(&fixture.db, CHAT, &fixture.turn, &call, title, image).unwrap();
            assert_eq!(
                receipt["provenance"]["match"],
                "linked_descriptive_image_alt"
            );
            assert_eq!(receipt["provenance"]["product_page"], home);
            assert_eq!(receipt["provenance"]["product_name"], title);
            assert_eq!(receipt["provenance"]["observed_product_link"], detail);
            assert_eq!(receipt["provenance"]["observed_image_label"], alt);
            assert_eq!(receipt["provenance"]["observed_image_url"], picture);
            assert_eq!(
                receipt["provenance"]["sha256"],
                format!("{:x}", Sha256::digest(&bytes))
            );
        }
    }

    #[test]
    fn descriptive_homepage_matching_rejects_ambiguous_or_unanchored_variants() {
        let home = "https://acme.example.com/";
        let title = "Acme Field Notebook";
        let asset = r#"<img alt="Acme Field Notebook beside a pen" src="/navy.png">"#;
        let link = r#"<a href="/products/field-notebook">Field Notebook</a>"#;
        let conflicting_link =
            r#"<a href="/products/field-notebook?variant=red">Field Notebook</a>"#;
        let conflicting_alt =
            r#"<img alt="Acme Field Notebook in Red, front view" src="/red.png">"#;
        let base = format!("<section>{asset}{link}</section>");
        let too_deep = format!("<main>{asset}<section><div><div><div><div><div><div>{link}</div></div></div></div></div></div></section></main>");
        let cases = [
            (
                title,
                format!("<main>{base}{conflicting_link}</main>"),
                None,
                None,
            ),
            (
                title,
                format!("<main>{base}{conflicting_alt}</main>"),
                None,
                None,
            ),
            (
                title,
                format!("<main>{asset}</main><footer>{link}</footer>"),
                None,
                None,
            ),
            (
                title,
                format!("<main><div hidden><figure>{asset}{link}</figure></div></main>"),
                None,
                None,
            ),
            (
                title,
                format!("<main><nav><section>{asset}{link}</section></nav></main>"),
                None,
                None,
            ),
            (title, too_deep, None, None),
            (
                title,
                format!(
                    r#"<main>{asset}<a href="https://other.example.com/products/notebook">Field Notebook</a></main>"#
                ),
                None,
                None,
            ),
            (
                title,
                format!(r#"<main>{asset}<a href="/cart/add">Field Notebook</a></main>"#),
                None,
                None,
            ),
            (
                title,
                format!(r#"<main>{asset}<a href="/">Field Notebook</a></main>"#),
                None,
                None,
            ),
            (
                title,
                base.clone(),
                Some("Acme Field Notebook from above"),
                None,
            ),
            (title, base.clone(), None, Some("NB-12")),
            ("Acme Field Notebook in Blue", base, None, None),
            (
                "Field Notebook",
                format!(
                    r#"<main><img alt="Other Field Notebook beside a pen" src="/navy.png">{link}</main>"#
                ),
                None,
                None,
            ),
        ];
        for (query, html, explicit_label, sku) in cases {
            let result = verify_public_image(home, query, explicit_label, sku, None, |url, accept, _| {
                assert_eq!(
                    accept, PAGE_TYPES,
                    "No photo should be downloaded for {query}: {html}"
                );
                let document = if url == home {
                    html.as_str()
                } else {
                    "<section>No matching photo</section>"
                };
                Ok(reply(url, "text/html", document.as_bytes()))
            });
            assert!(
                result.is_err(),
                "Expected verifier rejection for {query}: {html}"
            );
        }
    }

    #[test]
    fn storefront_image_subject_selects_the_exact_homepage_tin_or_whisk() {
        let home = "https://kageha.ca/";
        let tin = "Kageha Signature Ceremonial matcha tin beside a whisked bowl";
        let whisk = "Signature Ceremonial whisk top-down";
        let page = format!(
            r#"<main><section>
          <img alt="{tin}" src="/tin.png"><img alt="{whisk}" src="/whisk.png">
          <a href="/products/signature-ceremonial-matcha">Signature Ceremonial</a>
        </section></main>"#
        );
        for title in ["Signature Ceremonial", "Kageha Signature Ceremonial"] {
            for (subject, label) in [("tin", tin), ("whisk", whisk)] {
                let asset = format!("https://kageha.ca/{subject}.png");
                let bytes = color_photo(if subject == "tin" {
                    [11, 55, 22]
                } else {
                    [22, 55, 11]
                });
                let found = verify_public_image(
                    home,
                    title,
                    None,
                    None,
                    Some(subject),
                    |url, accept, _| {
                        if accept == PAGE_TYPES {
                            assert_eq!(url, home);
                            Ok(reply(home, "text/html", page.as_bytes()))
                        } else {
                            assert_eq!(url, asset);
                            Ok(reply(url, "image/png", bytes.clone()))
                        }
                    },
                )
                .unwrap();
                let fixture = Fixture::new();
                let call = json!({"name":"retrieve_storefront_image","id":"subject-photo","arguments":{
                    "product_url":home,"expected_product":title,"expected_image_subject":subject
                }});
                let receipt =
                    register(&fixture.db, CHAT, &fixture.turn, &call, title, found).unwrap();
                assert_eq!(receipt["provenance"]["observed_image_label"], label);
                assert_eq!(receipt["provenance"]["image_subject"], subject);
                assert_eq!(receipt["provenance"]["product_page"], home);
                assert_eq!(receipt["provenance"]["observed_image_url"], asset);
                assert_eq!(receipt["sha256"], format!("{:x}", Sha256::digest(&bytes)));
            }
        }

        let duplicate = format!(
            "{page}<main><img alt=\"Signature Ceremonial other tin\" src=\"/tin-two.png\"></main>"
        );
        for (html, subject) in [
            (&page, None),
            (&duplicate, Some("tin")),
            (&page, Some("whisk holder")),
        ] {
            let failed = verify_public_image(
                home,
                "Signature Ceremonial",
                None,
                None,
                subject,
                |url, accept, _| {
                    assert_eq!(
                        accept, PAGE_TYPES,
                        "An ambiguous or unsupported subject must not download an image"
                    );
                    Ok(reply(
                        url,
                        "text/html",
                        if url == home {
                            html.as_bytes()
                        } else {
                            b"<main></main>"
                        },
                    ))
                },
            );
            assert!(failed.is_err());
        }
    }

    #[test]
    fn storefront_image_subject_preserves_sku_and_explicit_label_binding() {
        let page_url = "https://acme.example.com/products/ceremonial";
        let tin = "Ceremonial Green matcha tin, front view";
        let whisk = "Ceremonial Green whisk top-down";
        let page = |sku_image: &str| {
            format!(
                r#"<main><script type="application/ld+json">
          {{"@type":"Product","name":"Ceremonial Green","sku":"KT-10","image":"{sku_image}"}}
        </script><img alt="{tin}" src="/tin.png"><img alt="{whisk}" src="/whisk.png"></main>"#
            )
        };
        for (sku_image, label, sku, matches) in [
            ("/tin.png", Some(tin), Some("KT-10"), true),
            ("/tin.png", None, Some("KT-10"), true),
            ("/whisk.png", None, Some("KT-10"), false),
            ("/whisk.png", Some(tin), Some("KT-10"), false),
            ("/tin.png", Some(tin), Some("KT-11"), false),
            ("/tin.png", Some(whisk), None, false),
            ("/whisk.png", Some(tin), None, true),
        ] {
            let html = page(sku_image);
            let result = verify_public_image(
                page_url,
                "Ceremonial Green",
                label,
                sku,
                Some("matcha tin"),
                |url, accept, _| {
                    if accept == PAGE_TYPES {
                        Ok(reply(url, "text/html", html.as_bytes()))
                    } else {
                        assert!(
                            matches,
                            "A mismatched label or SKU reached the image download"
                        );
                        assert!(url.ends_with("/tin.png"));
                        Ok(reply(url, "image/png", photo()))
                    }
                },
            );
            assert_eq!(result.is_ok(), matches);
            if let Ok(found) = result {
                assert_eq!(found.observed_label.as_deref(), Some(tin));
                assert_eq!(found.subject.as_deref(), Some("matcha tin"));
                assert_eq!(found.sku.as_deref(), sku);
            }
        }
    }

    #[test]
    fn storefront_image_subject_distinguishes_schema_image_roles_from_conflict() {
        let home = "https://acme.example.com/";
        for (schema_alt, unique) in [
            ("Bamboo whisk from above", true),
            ("Close view of a matcha tin", false),
        ] {
            let html = format!(
                r#"<main><section>
              <script type="application/ld+json">{{"@type":"Product","name":"Ceremonial Green","image":"/schema.png"}}</script>
              <img alt="{schema_alt}" src="/schema.png">
              <img alt="Ceremonial Green tin beside a cup" src="/linked.png">
              <a href="/products/ceremonial">Ceremonial Green</a>
            </section></main>"#
            );
            let result = verify_public_image(
                home,
                "Ceremonial Green",
                None,
                None,
                Some("tin"),
                |url, accept, _| {
                    if accept == PAGE_TYPES {
                        assert_eq!(url, home);
                        Ok(reply(home, "text/html", html.as_bytes()))
                    } else {
                        assert!(
                            unique,
                            "Competing descriptions for the same subject must stop before download"
                        );
                        assert_eq!(url, "https://acme.example.com/linked.png");
                        Ok(reply(url, "image/png", photo()))
                    }
                },
            );
            assert_eq!(result.is_ok(), unique);
        }
    }

    #[test]
    fn storefront_image_subject_is_bounded_and_excludes_product_title_words_from_longer_alts() {
        assert!(valid_image_subject("whisk"));
        assert!(valid_image_subject("matcha tin front view"));
        for invalid in [
            "",
            " tin",
            "Tin",
            "tin  lid",
            "tin/lid",
            "tin2",
            "with four words plus one",
            &"x".repeat(49),
        ] {
            assert!(!valid_image_subject(invalid), "{invalid}");
            assert!(verify_public_image(
                "https://acme.example.com/",
                "Ceremonial Green",
                None,
                None,
                Some(invalid),
                |_, _, _| { panic!("Invalid subject must be rejected before the page request") }
            )
            .is_err());
        }
        assert!(!alt_describes_subject(
            "Ceremonial Green beside a whisked bowl",
            "ceremonial green",
            "whisk"
        ));
        assert!(!alt_describes_subject(
            "Ceremonial Tin with a whisk",
            "ceremonial tin",
            "tin"
        ));
        assert!(alt_describes_subject(
            "Ceremonial Tin, front of the tin",
            "ceremonial tin",
            "tin"
        ));
    }

    #[test]
    fn only_a_safe_image_from_the_requested_storefront_is_fetched() {
        let url = "https://shop.example.com/";
        let unavailable = r#"<img alt="Ceremonial Tin" src="https://192.168.1.2/local.jpg">"#;
        let failure = verify_public_image(url, "Ceremonial Tin", None, None, None, |next, _, _| {
            assert_eq!(next, url);
            Ok(reply(url, "text/html", unavailable.as_bytes()))
        })
        .err()
        .unwrap();
        assert_eq!(failure.kind(), io::ErrorKind::NotFound);
        let error = verify_public_image(url, "Ceremonial Tin", None, None, None, |next, _, _| {
            assert_eq!(next, url);
            Ok(reply(
                "https://other-store.example.com/",
                "text/html",
                unavailable.as_bytes(),
            ))
        })
        .err()
        .unwrap();
        assert!(error.to_string().contains("another storefront"));
    }
}

//! Place the original product pixels on an existing slide without redrawing its layout.

use super::decode_image;
use image::{
    imageops, DynamicImage, GrayImage, ImageBuffer, Luma, Pixel, Primitive, Rgba, RgbaImage,
};
use std::io::{self, Cursor};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn matte(image: DynamicImage) -> io::Result<GrayImage> {
    match image {
        DynamicImage::ImageLuma8(gray) => Ok(gray),
        DynamicImage::ImageLuma16(gray) => Ok(DynamicImage::ImageLuma16(gray).into_luma8()),
        _ => mask_channel(image.into_rgba8()),
    }
}

fn mask_channel<T: Primitive>(
    rgba: ImageBuffer<Rgba<T>, Vec<T>>,
) -> io::Result<ImageBuffer<Luma<T>, Vec<T>>>
where
    Rgba<T>: Pixel<Subpixel = T>,
{
    let uses_alpha = rgba.pixels().any(|p| p[3] != T::DEFAULT_MAX_VALUE);
    if !uses_alpha && rgba.pixels().any(|p| p[0] != p[1] || p[1] != p[2]) {
        return Err(invalid("Use a grayscale mask or a mask with transparency"));
    }
    let channel = if uses_alpha { 3 } else { 0 };
    Ok(ImageBuffer::from_fn(rgba.width(), rgba.height(), |x, y| {
        Luma([rgba.get_pixel(x, y)[channel]])
    }))
}

type Point = [i64; 2];
type Edge = [Point; 2];

fn cross([ax, ay]: Point, [bx, by]: Point, [cx, cy]: Point) -> i64 {
    (bx - ax) * (cy - ay) - (by - ay) * (cx - ax)
}

fn within([ax, ay]: Point, [bx, by]: Point, [x, y]: Point) -> bool {
    (ax.min(bx)..=ax.max(bx)).contains(&x) && (ay.min(by)..=ay.max(by)).contains(&y)
}

fn edges_meet([a, b]: Edge, [c, d]: Edge) -> bool {
    let [ac, ad, ca, cb] = [
        cross(a, b, c),
        cross(a, b, d),
        cross(c, d, a),
        cross(c, d, b),
    ];
    ac.signum() * ad.signum() == -1 && ca.signum() * cb.signum() == -1
        || ac == 0 && within(a, b, c)
        || ad == 0 && within(a, b, d)
        || ca == 0 && within(c, d, a)
        || cb == 0 && within(c, d, b)
}

fn contour_edges(contour: &[[u32; 2]], (width, height): (u32, u32)) -> io::Result<Vec<Edge>> {
    let contour = match contour {
        [first, .., last] if first == last => &contour[..contour.len() - 1],
        _ => contour,
    };
    if !(3..=64).contains(&contour.len()) {
        return Err(invalid("A product contour needs 3 to 64 vertices"));
    }
    for (index, &[x, y]) in contour.iter().enumerate() {
        if x > width || y > height || contour[..index].contains(&[x, y]) {
            return Err(invalid(
                "Use distinct contour vertices inside the mask canvas",
            ));
        }
    }
    let vertices: Vec<_> = contour.iter().map(|point| point.map(i64::from)).collect();
    let edges: Vec<_> = vertices
        .iter()
        .copied()
        .zip(vertices.iter().copied().cycle().skip(1))
        .map(|(a, b)| [a, b])
        .collect();
    let area: i64 = edges.iter().map(|&[a, b]| cross([0, 0], a, b)).sum();
    if area == 0 {
        return Err(invalid("The product contour needs to enclose an area"));
    }
    for (i, &[a, b]) in edges.iter().enumerate() {
        let c = edges[(i + 1) % edges.len()][1];
        if cross(a, b, c) == 0 && (within(a, b, c) || within(b, c, a)) {
            return Err(invalid("The product contour cannot retrace an edge"));
        }
        for (j, &edge) in edges.iter().enumerate().skip(i + 2) {
            if (i != 0 || j != edges.len() - 1) && edges_meet([a, b], edge) {
                return Err(invalid(
                    "The product contour must not cross or touch itself",
                ));
            }
        }
    }
    Ok(edges)
}

const SUBPIXELS: usize = 4;

// Quantize a horizontal intersection to the first covered subpixel center.
// Rasterize spans instead of testing every pixel against the full contour.
fn scanline(edges: &[Edge], y: usize, intersections: &mut Vec<usize>) {
    intersections.clear();
    let grid = (2 * SUBPIXELS) as i64;
    let sample_y = 2 * y as i64 + 1;
    for &[a, b] in edges {
        let ([ax, ay], [bx, by]) = if a[1] < b[1] { (a, b) } else { (b, a) };
        if (grid * ay..grid * by).contains(&sample_y) {
            let dy = by - ay;
            let x = grid * ax * dy + (sample_y - grid * ay) * (bx - ax);
            let first_center = -((dy - x).div_euclid(2 * dy));
            intersections.push(first_center as usize);
        }
    }
    intersections.sort_unstable();
}

fn clip_gray<T: Primitive>(
    mask: ImageBuffer<Luma<T>, Vec<T>>,
    edges: &[Edge],
    attenuate: impl Fn(T, u32) -> T,
) -> ImageBuffer<Luma<T>, Vec<T>> {
    let [left, top, width, height] = bounds(edges.iter().map(|&[[x, y], _]| (x as u32, y as u32)))
        .expect("a validated contour has vertices");
    let left = left as usize;
    let mut coverage = vec![0_u32; width as usize - 1];
    let mut crossings = Vec::with_capacity(edges.len());
    let mut clipped = ImageBuffer::new(mask.width(), mask.height());
    for y in top..top + height - 1 {
        coverage.fill(0);
        for subrow in y as usize * SUBPIXELS..(y as usize + 1) * SUBPIXELS {
            scanline(edges, subrow, &mut crossings);
            for span in crossings.chunks_exact(2) {
                let (start, end) = (span[0], span[1]);
                for x in start / SUBPIXELS..end.div_ceil(SUBPIXELS) {
                    let covered = end.min((x + 1) * SUBPIXELS) - start.max(x * SUBPIXELS);
                    coverage[x - left] += covered as u32;
                }
            }
        }
        for (offset, samples) in coverage.iter().copied().enumerate() {
            if samples != 0 {
                let x = (left + offset) as u32;
                clipped.put_pixel(x, y, Luma([attenuate(mask.get_pixel(x, y)[0], samples)]));
            }
        }
    }
    clipped
}

/// Intersect the existing alpha with a simple polygon in original photo pixel-edge
/// coordinates. Vertices can touch the canvas boundary. The PNG retains the
/// original mask dimensions and alpha precision.
pub(crate) fn clip_mask(mask: &[u8], contour: &[[u32; 2]]) -> io::Result<Vec<u8>> {
    let mask = decode_image(mask)?.0;
    let edges = contour_edges(contour, (mask.width(), mask.height()))?;
    let full = (SUBPIXELS * SUBPIXELS) as u32;
    let scale = |alpha: u32, samples: u32| (alpha * samples + full / 2) / full;
    let clip16 = |mask| {
        clip_gray(mask, &edges, |alpha, samples| {
            scale(u32::from(alpha), samples) as u16
        })
    };
    let clipped = match mask {
        DynamicImage::ImageLuma16(gray) => DynamicImage::ImageLuma16(clip16(gray)),
        DynamicImage::ImageLumaA16(_)
        | DynamicImage::ImageRgb16(_)
        | DynamicImage::ImageRgba16(_) => {
            DynamicImage::ImageLuma16(clip16(mask_channel(mask.into_rgba16())?))
        }
        _ => DynamicImage::ImageLuma8(clip_gray(matte(mask)?, &edges, |alpha, samples| {
            scale(u32::from(alpha), samples) as u8
        })),
    };
    let mut bytes = Cursor::new(Vec::new());
    clipped
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    Ok(bytes.into_inner())
}

fn bounds(pixels: impl Iterator<Item = (u32, u32)>) -> Option<[u32; 4]> {
    let mut pixels = pixels;
    let (x, y) = pixels.next()?;
    let (left, top, right, bottom) = pixels
        .fold((x, y, x, y), |(left, top, right, bottom), (x, y)| {
            (left.min(x), top.min(y), right.max(x), bottom.max(y))
        });
    Some([left, top, right + 1 - left, bottom + 1 - top])
}

fn cutout(mut photo: RgbaImage, mask: GrayImage) -> io::Result<RgbaImage> {
    if photo.dimensions() != mask.dimensions() {
        return Err(invalid("The mask must match the source photo dimensions"));
    }
    let [left, top, width, height] = bounds(
        mask.enumerate_pixels()
            .filter_map(|(x, y, pixel)| (pixel[0] != 0).then_some((x, y))),
    )
    .ok_or_else(|| invalid("The product mask is empty"))?;
    // Testing the cropped corners rejects both a full rectangle and a padded
    // rectangle, including a rectangle with a hole punched through its center.
    if [left, left + width - 1].iter().all(|&x| {
        [top, top + height - 1]
            .iter()
            .all(|&y| mask.get_pixel(x, y)[0] != 0)
    }) {
        return Err(invalid(
            "The product mask must follow the silhouette instead of covering a box",
        ));
    }
    for (pixel, alpha) in photo.pixels_mut().zip(mask.pixels()) {
        pixel[3] = ((u16::from(pixel[3]) * u16::from(alpha[0]) + 127) / 255) as u8;
    }
    let [left, top, width, height] = bounds(
        photo
            .enumerate_pixels()
            .filter_map(|(x, y, pixel)| (pixel[3] != 0).then_some((x, y))),
    )
    .ok_or_else(|| invalid("The product photo and mask have no visible overlap"))?;
    Ok(imageops::crop_imm(&photo, left, top, width, height).to_image())
}

fn fit_product(photo: RgbaImage, width: u32, height: u32) -> RgbaImage {
    let (source_width, source_height) = photo.dimensions();
    let (width, height) = if u64::from(source_width) * u64::from(height)
        > u64::from(source_height) * u64::from(width)
    {
        (width, (source_height * width / source_width).max(1))
    } else {
        ((source_width * height / source_height).max(1), height)
    };
    if photo.dimensions() == (width, height) {
        return photo;
    }
    // Scale premultiplied channels so transparent background RGB cannot bleed
    // into the visible edge. Keeping 16-bit intermediates avoids losing color
    // precision when the mask is thin or partially transparent.
    let premultiplied = ImageBuffer::from_fn(source_width, source_height, |x, y| {
        let [r, g, b, a] = photo.get_pixel(x, y).0.map(u16::from);
        Rgba([r * a, g * a, b * a, a * 255])
    });
    let resized = imageops::resize(
        &premultiplied,
        width,
        height,
        imageops::FilterType::Lanczos3,
    );
    ImageBuffer::from_fn(width, height, |x, y| {
        let [r, g, b, a] = resized.get_pixel(x, y).0.map(u32::from);
        let alpha = ((a + 127) / 255).min(255) as u8;
        if alpha == 0 {
            return Rgba([0, 0, 0, 0]);
        }
        let color = |value: u32| ((value * 255 + a / 2) / a).min(255) as u8;
        Rgba([color(r), color(g), color(b), alpha])
    })
}

fn clean_canvas(
    base: RgbaImage,
    clean: Option<&[u8]>,
    [left, top, right, bottom]: [u32; 4],
) -> io::Result<RgbaImage> {
    let Some(clean) = clean else { return Ok(base) };
    let clean = decode_image(clean)?.0.into_rgba8();
    if clean.dimensions() != base.dimensions() {
        return Err(invalid(
            "The clean slide must match the original dimensions",
        ));
    }
    if clean.enumerate_pixels().any(|(x, y, pixel)| {
        (x < left || x >= right || y < top || y >= bottom) && pixel != base.get_pixel(x, y)
    }) {
        return Err(invalid(
            "The clean slide changed pixels outside the edit area",
        ));
    }
    Ok(clean)
}

pub(crate) fn revise(
    base: &[u8],
    photo: &[u8],
    mask: &[u8],
    clean: Option<&[u8]>,
    area: [u32; 4],
) -> io::Result<Vec<u8>> {
    revise_in_area(base, photo, mask, clean, area, area)
}

pub(crate) fn revise_in_area(
    base: &[u8],
    photo: &[u8],
    mask: &[u8],
    clean: Option<&[u8]>,
    area: [u32; 4],
    product_box: [u32; 4],
) -> io::Result<Vec<u8>> {
    let [x, y, width, height] = area;
    let base = decode_image(base)?.0;
    // Expanding an 8-bit slide to RGBA is lossless. Converting a 16-bit
    // background would change pixels even outside the declared edit area.
    if matches!(
        base.color(),
        image::ColorType::L16
            | image::ColorType::La16
            | image::ColorType::Rgb16
            | image::ColorType::Rgba16
    ) {
        return Err(invalid("Use an 8-bit original slide for a product cutout"));
    }
    let base = base.into_rgba8();
    let right = x
        .checked_add(width)
        .filter(|&right| width != 0 && right <= base.width());
    let bottom = y
        .checked_add(height)
        .filter(|&bottom| height != 0 && bottom <= base.height());
    let (Some(right), Some(bottom)) = (right, bottom) else {
        return Err(invalid("Place the edit area inside the original slide"));
    };
    let [product_x, product_y, product_width, product_height] = product_box;
    if product_x < x
        || product_y < y
        || product_width == 0
        || product_height == 0
        || product_x
            .checked_add(product_width)
            .is_none_or(|edge| edge > right)
        || product_y
            .checked_add(product_height)
            .is_none_or(|edge| edge > bottom)
    {
        return Err(invalid("Place the product box wholly inside the edit area"));
    }
    let mut canvas = clean_canvas(base, clean, [x, y, right, bottom])?;
    let photo = decode_image(photo)?.0.into_rgba8();
    let mask = matte(decode_image(mask)?.0)?;
    let product = fit_product(cutout(photo, mask)?, product_width, product_height);
    let left = product_x + (product_width - product.width()) / 2;
    let top = product_y + (product_height - product.height()) / 2;
    imageops::overlay(&mut canvas, &product, i64::from(left), i64::from(top));

    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(canvas)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    const BASE: Rgba<u8> = Rgba([14, 36, 55, 255]);
    const PRODUCT: Rgba<u8> = Rgba([238, 44, 29, 255]);
    const LABEL: Rgba<u8> = Rgba([217, 111, 5, 255]);
    const BACKGROUND: Rgba<u8> = Rgba([0, 0, 250, 255]);

    fn png(image: impl Into<DynamicImage>) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image
            .into()
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn cross(x: u32, y: u32) -> bool {
        x.abs_diff(2) + y.abs_diff(2) <= 1
    }

    fn source() -> RgbaImage {
        RgbaImage::from_fn(5, 5, |x, y| {
            if (x, y) == (2, 2) {
                LABEL
            } else if cross(x, y) {
                PRODUCT
            } else {
                BACKGROUND
            }
        })
    }

    fn silhouette() -> GrayImage {
        GrayImage::from_fn(5, 5, |x, y| Luma([if cross(x, y) { 255 } else { 0 }]))
    }

    #[test]
    fn clips_existing_alpha_without_filling_holes_or_lowering_interior_precision() {
        let source = RgbaImage::from_fn(5, 5, |x, y| {
            Rgba([
                255,
                0,
                200,
                match (x, y) {
                    (1, 1) => 73,
                    (1, 2) => 0,
                    _ => 160,
                },
            ])
        });
        let triangle = [[1, 1], [4, 1], [1, 4]];
        let rgba_png = png(source.clone());
        let output = clip_mask(&rgba_png, &triangle).unwrap();
        let closed_reverse = [[1, 1], [1, 4], [4, 1], [1, 1]];
        assert_eq!(output, clip_mask(&rgba_png, &closed_reverse).unwrap());
        let gray = decode_image(&output).unwrap().0.into_luma8();
        assert_eq!(gray.dimensions(), source.dimensions());
        assert_eq!(gray.get_pixel(1, 1)[0], 73);
        assert_eq!(gray.get_pixel(1, 2)[0], 0);
        assert_eq!(gray.get_pixel(2, 2)[0], 60);
        assert_eq!(gray.get_pixel(4, 4)[0], 0);
        assert!(gray
            .enumerate_pixels()
            .all(|(x, y, p)| p[0] <= source.get_pixel(x, y)[3]));

        let gray16 = png(ImageBuffer::from_pixel(5, 5, Luma([765_u16])));
        let clipped16 = decode_image(&clip_mask(&gray16, &triangle).unwrap())
            .unwrap()
            .0;
        assert_eq!(clipped16.color(), image::ColorType::L16);
        let gray16 = clipped16.into_luma16();
        assert_eq!(gray16.get_pixel(1, 1)[0], 765);
        assert_eq!(gray16.get_pixel(2, 2)[0], 287);
    }

    #[test]
    fn rejects_invalid_contours() {
        let mask = png(silhouette());
        let invalid: &[&[[u32; 2]]] = &[
            &[[0, 0], [1, 0]],
            &[[0, 0], [2, 2], [4, 4]],
            &[[0, 0], [6, 0], [0, 4]],
            &[[0, 0], [4, 0], [2, 0], [2, 3], [0, 4]],
            &[[0, 0], [4, 4], [0, 4], [3, 0]],
            &[[0, 0], [4, 0], [4, 4], [4, 0], [0, 4]],
            &[[0, 0], [4, 0], [4, 4], [2, 0], [0, 4]],
        ];
        for contour in invalid {
            let error = clip_mask(&mask, contour).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{contour:?}");
        }
        let entire_canvas = [[0, 0], [5, 0], [5, 5], [0, 5]];
        let clipped = clip_mask(&mask, &entire_canvas).unwrap();
        assert_eq!(decode_image(&clipped).unwrap().0.into_luma8(), silhouette());
    }

    #[test]
    fn grounds_the_product_in_a_separate_box_without_enlarging_the_edit() {
        let clean = RgbaImage::from_pixel(8, 8, BASE);
        let mut original = clean.clone();
        original.put_pixel(2, 2, BACKGROUND);
        let original = png(original);
        let clean = png(clean);
        let product = png(source());
        let mask = png(silhouette());
        let area = [2, 2, 5, 5];
        let placed =
            revise_in_area(&original, &product, &mask, Some(&clean), area, [2, 4, 3, 3]).unwrap();
        let output = decode_image(&placed).unwrap().0.into_rgba8();
        for (x, y, pixel) in output.enumerate_pixels() {
            let expected = if (x, y) == (3, 5) {
                LABEL
            } else if x.abs_diff(3) + y.abs_diff(5) == 1 {
                PRODUCT
            } else {
                BASE
            };
            assert_eq!(*pixel, expected, "Unexpected RGBA at ({x}, {y})");
        }
        for invalid_box in [
            [1, 2, 3, 3],
            [2, 2, 0, 1],
            [5, 5, 3, 3],
            [2, 2, u32::MAX, 1],
        ] {
            assert!(
                revise_in_area(&original, &product, &mask, Some(&clean), area, invalid_box)
                    .unwrap_err()
                    .to_string()
                    .contains("product box")
            );
        }
    }

    #[test]
    fn crops_mask_padding_and_keeps_original_product_and_layout_pixels() {
        let base = RgbaImage::from_fn(9, 7, |x, y| {
            if x == y {
                Rgba([x as u8, 7, 190, 125])
            } else {
                BASE
            }
        });
        let mask = RgbaImage::from_fn(5, 5, |x, y| {
            Rgba([255, 0, 200, if cross(x, y) { 255 } else { 0 }])
        });
        let bytes = revise(
            &png(base.clone()),
            &png(source()),
            &png(mask),
            None,
            [4, 2, 3, 3],
        )
        .unwrap();
        let output = decode_image(&bytes).unwrap().0.into_rgba8();
        assert_eq!(output.dimensions(), base.dimensions());
        for (x, y, pixel) in output.enumerate_pixels() {
            let expected = if (x, y) == (5, 3) {
                LABEL
            } else if x.abs_diff(5) + y.abs_diff(3) == 1 {
                PRODUCT
            } else {
                *base.get_pixel(x, y)
            };
            assert_eq!(*pixel, expected, "Unexpected RGBA at ({x}, {y})");
        }
    }

    #[test]
    fn resizing_does_not_blend_the_photo_background_into_transparent_edges() {
        let base = png(RgbaImage::from_pixel(15, 12, Rgba([0, 0, 0, 255])));
        let product = RgbaImage::from_fn(5, 5, |x, y| {
            if cross(x, y) {
                Rgba([224, 0, 0, 255])
            } else {
                BACKGROUND
            }
        });
        let edited = revise(
            &base,
            &png(product),
            &png(silhouette()),
            None,
            [2, 1, 10, 10],
        )
        .unwrap();
        let output = decode_image(&edited).unwrap().0.into_rgba8();
        assert!(
            output.pixels().any(|p| p[0] > 0 && p[0] < 200),
            "Expected softened edges"
        );
        assert!(
            output.pixels().all(|p| p[1] == 0 && p[2] == 0),
            "Blue source background leaked into the result"
        );
    }

    #[test]
    fn an_optional_clean_plate_changes_only_the_authorized_pixels() {
        let base = RgbaImage::from_pixel(8, 8, BASE);
        let mut clean = base.clone();
        clean.put_pixel(2, 2, Rgba([2, 115, 36, 255]));
        let base = png(base);
        let photo = png(source());
        let mask = png(silhouette());
        let edited = revise(
            &base,
            &photo,
            &mask,
            Some(&png(clean.clone())),
            [2, 2, 3, 3],
        )
        .unwrap();
        let output = decode_image(&edited).unwrap().0.into_rgba8();
        assert_eq!(output.get_pixel(2, 2), clean.get_pixel(2, 2));
        assert_eq!(output.get_pixel(3, 3), &LABEL);
        clean.put_pixel(7, 7, Rgba([BASE[0], BASE[1], BASE[2], 254]));
        assert!(
            revise(&base, &photo, &mask, Some(&png(clean)), [2, 2, 3, 3])
                .unwrap_err()
                .to_string()
                .contains("outside")
        );
        let wrong_size = png(RgbaImage::from_pixel(7, 8, BASE));
        assert!(
            revise(&base, &photo, &mask, Some(&wrong_size), [2, 2, 3, 3])
                .unwrap_err()
                .to_string()
                .contains("dimensions")
        );
    }

    #[test]
    fn rejects_empty_opaque_padded_box_wrong_size_and_invalid_edit_bounds() {
        let base = png(RgbaImage::from_pixel(8, 8, BASE));
        let photo = png(source());
        let boxed = |x, y| {
            Luma([if (1..4).contains(&x) && (1..4).contains(&y) {
                255
            } else {
                0
            }])
        };
        let masks = [
            (GrayImage::from_pixel(5, 5, Luma([0])), "empty"),
            (GrayImage::from_pixel(5, 5, Luma([255])), "box"),
            (GrayImage::from_fn(5, 5, boxed), "box"),
            (GrayImage::from_pixel(4, 5, Luma([255])), "dimensions"),
        ];
        for (mask, problem) in masks {
            assert!(revise(&base, &photo, &png(mask), None, [2, 2, 3, 3])
                .unwrap_err()
                .to_string()
                .contains(problem));
        }
        let mask = png(silhouette());
        for area in [[3, 3, 0, 2], [7, 3, 2, 2], [u32::MAX, 3, 2, 2]] {
            assert!(revise(&base, &photo, &mask, None, area)
                .unwrap_err()
                .to_string()
                .contains("inside"));
        }
    }

    #[test]
    fn rejects_an_original_whose_pixel_depth_would_change_outside_the_edit() {
        let base = png(ImageBuffer::from_pixel(
            8,
            8,
            Rgba([1_u16, 300, 917, 65535]),
        ));
        let error = revise(
            &base,
            &png(source()),
            &png(silhouette()),
            None,
            [2, 2, 3, 3],
        )
        .unwrap_err();
        assert!(error.to_string().contains("8-bit"));
    }
}

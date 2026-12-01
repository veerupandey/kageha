use std::io;

pub(crate) const AVAILABLE: bool = cfg!(kageha_product_mask);

#[cfg(not(kageha_product_mask))]
pub(crate) fn create(_photo: &[u8], _crop: [u32; 4]) -> io::Result<Vec<u8>> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "Local product masks are unavailable on this host"))
}

#[cfg(kageha_product_mask)]
pub(crate) fn create(photo: &[u8], [x, y, width, height]: [u32; 4]) -> io::Result<Vec<u8>> {
    use image::{imageops, DynamicImage, GrayImage, ImageFormat};
    use std::io::Cursor;

    unsafe extern "C" {
        fn kageha_product_cutout_mask(input: *const u8, width: isize, height: isize,
            output: *mut u8, capacity: isize) -> isize;
    }

    let photo = super::decode_image(photo)?.0;
    if !(1..=2048).contains(&width) || !(1..=2048).contains(&height)
        || x.checked_add(width).is_none_or(|right| right > photo.width())
        || y.checked_add(height).is_none_or(|bottom| bottom > photo.height())
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "Select a crop inside the product photo, at most 2048 pixels on either side"));
    }
    let cropped = photo.crop_imm(x, y, width, height).into_rgba8();
    let count = (width as usize) * (height as usize);
    let mut alpha = vec![0; count];
    // Swift borrows both buffers synchronously. They contain width×height pixels.
    let written = unsafe { kageha_product_cutout_mask(cropped.as_ptr(), width as isize, height as isize,
        alpha.as_mut_ptr(), count as isize) };
    if written != count as isize || !alpha.iter().any(|&value| value >= 128) || alpha.iter().all(|&value| value > 16) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "Could not separate one product from its background. Try a tighter crop with the entire product visible."));
    }
    let crop = GrayImage::from_raw(width, height, alpha)
        .ok_or_else(|| io::Error::other("Local mask has invalid dimensions"))?;
    let mut canvas = GrayImage::new(photo.width(), photo.height());
    imageops::replace(&mut canvas, &crop, i64::from(x), i64::from(y));
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageLuma8(canvas).write_to(&mut output, ImageFormat::Png).map_err(io::Error::other)?;
    Ok(output.into_inner())
}

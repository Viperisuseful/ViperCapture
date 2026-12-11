use crate::contract::{ClipOptions, OutputFormat, ThumbnailOptions};
use crate::error::{RenderError, RenderResult};
use image::codecs::avif::AvifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{
    DynamicImage, ExtendedColorType, GenericImageView, ImageEncoder, ImageFormat, RgbaImage,
};
use serde_json::json;
use std::io::Cursor;

#[derive(Debug, Clone)]
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub content_type: &'static str,
    pub format: OutputFormat,
}

pub fn image_dimensions(bytes: &[u8]) -> RenderResult<(u32, u32)> {
    let image = image::load_from_memory(bytes).map_err(|_| {
        RenderError::new(
            "image_decode_failed",
            "Captured image could not be decoded.",
            500,
            false,
        )
    })?;
    Ok(image.dimensions())
}

/// Resize fitting within the requested dimensions, never upscaling past the
/// source — the same contract Pillow's `thumbnail()` gives the Python engine.
/// Capping at the source size is also the memory-safety boundary: a hostile
/// `width`/`height` pair can never allocate more than the capture itself.
/// Python's round(): halves go to the even neighbor, not away from zero.
fn round_half_even(value: f64) -> f64 {
    let floor = value.floor();
    let fraction = value - floor;
    if fraction < 0.5 {
        floor
    } else if fraction > 0.5 {
        floor + 1.0
    } else if (floor as u64) % 2 == 0 {
        floor
    } else {
        floor + 1.0
    }
}

pub fn resize_image(image: &DynamicImage, width: Option<u32>, height: Option<u32>) -> DynamicImage {
    if width.is_none() && height.is_none() {
        return image.clone();
    }
    let (source_width, source_height) = image.dimensions();
    let (target_width, target_height) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => {
            // Python multiplies the exact integers first and divides once;
            // dividing first loses the low bits and diverges by a pixel.
            let h = round_half_even((source_height as f64 * w as f64) / source_width as f64)
                .max(1.0) as u32;
            (w, h)
        }
        (None, Some(h)) => {
            let w = round_half_even((source_width as f64 * h as f64) / source_height as f64)
                .max(1.0) as u32;
            (w, h)
        }
        _ => unreachable!(),
    };
    // Pillow's thumbnail() exactly: never upscale; compare the box aspect
    // against the source aspect to find the constrained axis, derive the
    // other axis, and pick floor or ceil by whichever ratio lands closer to
    // the source aspect — ties go to the floor, as Python's min() does.
    if target_width >= source_width && target_height >= source_height {
        return image.clone();
    }
    fn round_aspect(number: f64, closer: impl Fn(u32) -> f64) -> u32 {
        let floor = number.floor() as u32;
        let ceil = number.ceil() as u32;
        let chosen = if closer(floor) <= closer(ceil) {
            floor
        } else {
            ceil
        };
        chosen.max(1)
    }
    let aspect = source_width as f64 / source_height as f64;
    let (mut final_width, mut final_height) = (target_width, target_height);
    if target_width as f64 / target_height as f64 >= aspect {
        let box_h = target_height as f64;
        final_width = round_aspect(box_h * aspect, |n| (aspect - n as f64 / box_h).abs());
    } else {
        let box_w = target_width as f64;
        final_height = round_aspect(box_w / aspect, |n| {
            if n == 0 {
                0.0
            } else {
                (aspect - box_w / n as f64).abs()
            }
        });
    }
    if final_width == source_width && final_height == source_height {
        image.clone()
    } else {
        image.resize_exact(
            final_width,
            final_height,
            image::imageops::FilterType::Lanczos3,
        )
    }
}

pub fn encode_image(
    image: &DynamicImage,
    format: OutputFormat,
    quality: Option<u32>,
    optimize_for_speed: bool,
) -> RenderResult<Vec<u8>> {
    let mut output = Vec::new();
    match format {
        OutputFormat::Png => {
            let compression = if optimize_for_speed {
                CompressionType::Fast
            } else {
                CompressionType::Default
            };
            let filter = if optimize_for_speed {
                PngFilterType::NoFilter
            } else {
                PngFilterType::Adaptive
            };
            let encoder = PngEncoder::new_with_quality(&mut output, compression, filter);
            let rgba = image.to_rgba8();
            encoder
                .write_image(
                    &rgba,
                    image.width(),
                    image.height(),
                    ExtendedColorType::Rgba8,
                )
                .map_err(|e| RenderError::internal(format!("PNG encoding failed: {e}")))?;
        }
        OutputFormat::Jpeg => {
            let rgb = flatten_to_rgb(image);
            let encoder = JpegEncoder::new_with_quality(
                &mut output,
                quality.unwrap_or(85).clamp(1, 100) as u8,
            );
            encoder
                .write_image(&rgb, image.width(), image.height(), ExtendedColorType::Rgb8)
                .map_err(|e| RenderError::internal(format!("JPEG encoding failed: {e}")))?;
        }
        OutputFormat::Webp => {
            let rgba = image.to_rgba8();
            let encoder = webp::Encoder::from_rgba(&rgba, image.width(), image.height());
            let quality = quality.unwrap_or(85).clamp(1, 100) as f32;
            let encoded = if optimize_for_speed {
                encoder.encode_lossless()
            } else {
                encoder.encode(quality)
            };
            output.extend_from_slice(&encoded);
        }
        OutputFormat::Avif => {
            let rgba = image.to_rgba8();
            let encoder = AvifEncoder::new_with_speed_quality(
                &mut output,
                if optimize_for_speed { 10 } else { 4 },
                quality.unwrap_or(85).clamp(1, 100) as u8,
            );
            encoder
                .write_image(
                    &rgba,
                    image.width(),
                    image.height(),
                    ExtendedColorType::Rgba8,
                )
                .map_err(|e| RenderError::internal(format!("AVIF encoding failed: {e}")))?;
        }
        _ => return Err(RenderError::internal("unsupported image output format")),
    }
    Ok(output)
}

fn flatten_to_rgb(image: &DynamicImage) -> Vec<u8> {
    let rgba = image.to_rgba8();
    let mut rgb = Vec::with_capacity((image.width() * image.height() * 3) as usize);
    for px in rgba.pixels() {
        let a = px[3] as u16;
        for channel in 0..3 {
            let c = px[channel] as u16;
            rgb.push(((c * a + 255 * (255 - a)) / 255) as u8);
        }
    }
    rgb
}

pub fn process_image(
    bytes: &[u8],
    format: OutputFormat,
    quality: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    optimize_for_speed: bool,
    max_output_bytes: usize,
    max_pixels: u64,
) -> RenderResult<EncodedImage> {
    let decoded = image::load_from_memory(bytes).map_err(|_| {
        RenderError::new(
            "image_decode_failed",
            "Captured image could not be decoded.",
            500,
            false,
        )
    })?;
    // No pre-allocation pixel check against the requested box: resizing
    // never upscales, so the output cannot exceed the decoded source the
    // process already holds, and the post-resize enforce below applies the
    // account limit to what is actually produced.
    let resized = resize_image(&decoded, width, height);
    enforce_pixels(resized.width(), resized.height(), max_pixels)?;
    let encoded = encode_image(&resized, format, quality, optimize_for_speed)?;
    enforce_bytes(encoded.len(), max_output_bytes)?;
    Ok(EncodedImage {
        bytes: encoded,
        width: resized.width(),
        height: resized.height(),
        content_type: content_type(format),
        format,
    })
}

pub fn generate_thumbnail(
    bytes: &[u8],
    options: &ThumbnailOptions,
    format: OutputFormat,
    quality: Option<u32>,
    max_output_bytes: usize,
    max_pixels: u64,
) -> RenderResult<EncodedImage> {
    let decoded = image::load_from_memory(bytes).map_err(|_| {
        RenderError::new(
            "image_decode_failed",
            "Captured image could not be decoded.",
            500,
            false,
        )
    })?;
    let resized = resize_image(&decoded, options.width, options.height);
    enforce_pixels(resized.width(), resized.height(), max_pixels)?;
    let encoded = encode_image(&resized, format, quality, false)?;
    enforce_bytes(encoded.len(), max_output_bytes)?;
    Ok(EncodedImage {
        bytes: encoded,
        width: resized.width(),
        height: resized.height(),
        content_type: content_type(format),
        format,
    })
}

pub fn crop_image(bytes: &[u8], clip: &ClipOptions) -> RenderResult<(Vec<u8>, u32, u32)> {
    let mut decoded = image::load_from_memory(bytes).map_err(|_| {
        RenderError::new(
            "image_decode_failed",
            "Captured image could not be decoded.",
            500,
            false,
        )
    })?;
    let x = clip.x.max(0.0) as u32;
    let y = clip.y.max(0.0) as u32;
    let width = clip.width.max(1.0) as u32;
    let height = clip.height.max(1.0) as u32;
    if x + width > decoded.width() || y + height > decoded.height() {
        return Err(RenderError::new("clip_outside_bounds", "Clip extends beyond captured page bounds.", 422, false).details(json!({"clip":{"x":clip.x,"y":clip.y,"width":clip.width,"height":clip.height},"page":{"width":decoded.width(),"height":decoded.height()}})));
    }
    let cropped = decoded.crop(x, y, width, height);
    let mut out = Vec::new();
    cropped
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .map_err(|e| RenderError::internal(format!("PNG crop encoding failed: {e}")))?;
    Ok((out, width, height))
}

pub fn slice_image(bytes: &[u8], height: u32, overlap: u32) -> RenderResult<Vec<(u32, RgbaImage)>> {
    let decoded = image::load_from_memory(bytes)
        .map_err(|_| {
            RenderError::new(
                "image_decode_failed",
                "Captured image could not be decoded.",
                500,
                false,
            )
        })?
        .to_rgba8();
    let mut output = Vec::new();
    let stride = height - overlap;
    let mut y = 0u32;
    while y < decoded.height() {
        let h = height.min(decoded.height() - y);
        output.push((
            y,
            image::imageops::crop_imm(&decoded, 0, y, decoded.width(), h).to_image(),
        ));
        if y + h >= decoded.height() {
            break;
        }
        y += stride;
    }
    Ok(output)
}

pub fn content_type(format: OutputFormat) -> &'static str {
    match format {
        OutputFormat::Png => "image/png",
        OutputFormat::Jpeg => "image/jpeg",
        OutputFormat::Webp => "image/webp",
        OutputFormat::Avif => "image/avif",
        OutputFormat::Pdf => "application/pdf",
        OutputFormat::Html => "text/html; charset=utf-8",
        OutputFormat::Markdown => "text/markdown; charset=utf-8",
        OutputFormat::Metadata => "application/json",
        OutputFormat::Webm => "video/webm",
        OutputFormat::Mp4 => "video/mp4",
        OutputFormat::Gif => "image/gif",
    }
}

pub fn enforce_bytes(size: usize, max_bytes: usize) -> RenderResult<()> {
    if size > max_bytes {
        return Err(RenderError::new(
            "output_too_large",
            format!("Generated artifact exceeds the {max_bytes} byte output limit."),
            413,
            false,
        )
        .details(json!({"limit_bytes":max_bytes,"size_bytes":size})));
    }
    Ok(())
}

pub fn enforce_pixels(width: u32, height: u32, max_pixels: u64) -> RenderResult<()> {
    let pixels = width as u64 * height as u64;
    if pixels > max_pixels {
        return Err(RenderError::new(
            "output_too_large",
            format!("Generated image exceeds the {max_pixels} pixel output limit."),
            413,
            false,
        )
        .details(
            json!({"limit_pixels":max_pixels,"pixels":pixels,"width":width,"height":height}),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    #[test]
    fn resize_fits_within_box_preserving_aspect() {
        // Pillow thumbnail() semantics: 1000x500 into an 800x1000 box is
        // 800x400 — fitted, never distorted, never upscaled.
        let image = DynamicImage::new_rgb8(1000, 500);
        let out = resize_image(&image, Some(800), Some(1000));
        assert_eq!(out.dimensions(), (800, 400));
    }

    #[test]
    fn resize_aspect_tie_goes_to_floor_like_pillow() {
        // Pillow: 30x120 into a 10x10 box is 2x10 — floor and ceil are
        // equidistant from the source aspect and the tie breaks downward.
        let image = DynamicImage::new_rgb8(30, 120);
        let out = resize_image(&image, Some(10), Some(10));
        assert_eq!(out.dimensions(), (2, 10));
    }

    #[test]
    fn resize_missing_axis_matches_python_operand_order() {
        // 120x100 with only width 69 requested: Python computes
        // round(100 * 69 / 120) = 58 — dividing first would yield 57.
        let image = DynamicImage::new_rgb8(120, 100);
        let out = resize_image(&image, Some(69), None);
        assert_eq!(out.dimensions(), (69, 58));
    }

    #[test]
    fn resize_never_upscales() {
        let image = DynamicImage::new_rgb8(100, 50);
        let out = resize_image(&image, Some(800), Some(800));
        assert_eq!(out.dimensions(), (100, 50));
    }

    #[test]
    fn resize_single_axis_derives_the_other() {
        let image = DynamicImage::new_rgb8(1000, 500);
        let out = resize_image(&image, Some(500), None);
        assert_eq!(out.dimensions(), (500, 250));
    }
}

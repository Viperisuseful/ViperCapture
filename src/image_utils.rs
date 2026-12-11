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
pub fn resize_image(image: &DynamicImage, width: Option<u32>, height: Option<u32>) -> DynamicImage {
    if width.is_none() && height.is_none() {
        return image.clone();
    }
    let (source_width, source_height) = image.dimensions();
    let (target_width, target_height) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => {
            let h = ((source_height as f64) * (w as f64 / source_width as f64))
                .round()
                .max(1.0) as u32;
            (w, h)
        }
        (None, Some(h)) => {
            let w = ((source_width as f64) * (h as f64 / source_height as f64))
                .round()
                .max(1.0) as u32;
            (w, h)
        }
        _ => unreachable!(),
    };
    let target_width = target_width.min(source_width);
    let target_height = target_height.min(source_height);
    if target_width == source_width && target_height == source_height {
        image.clone()
    } else {
        image.resize_exact(
            target_width,
            target_height,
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
    if let (Some(w), Some(h)) = (width, height) {
        enforce_pixels(w, h, max_pixels)?;
    } else {
        enforce_pixels(
            width.unwrap_or(decoded.width()).min(decoded.width()),
            height.unwrap_or(decoded.height()).min(decoded.height()),
            max_pixels,
        )?;
    }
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
    if let (Some(w), Some(h)) = (options.width, options.height) {
        enforce_pixels(w, h, max_pixels)?;
    }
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

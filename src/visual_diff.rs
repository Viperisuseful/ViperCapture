use crate::engine::write_zip;
use crate::error::{RenderError, RenderResult};
use image::{ImageEncoder, Rgba, RgbaImage};
use serde_json::json;

pub const MAX_DIFF_INPUT_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_DIFF_PIXELS: u64 = 8_000_000;

#[derive(Debug, Clone)]
pub struct VisualDiff {
    pub changed_pixels: u64,
    pub total_pixels: u64,
    pub ratio: f64,
    pub passed: bool,
    pub bounding_box: Option<(u32, u32, u32, u32)>,
    pub diff_png: Vec<u8>,
}
impl VisualDiff {
    pub fn report(&self) -> serde_json::Value {
        json!({
            "changed_pixels":self.changed_pixels,
            "total_pixels":self.total_pixels,
            "difference_ratio":self.ratio,
            "passed":self.passed,
            "bounding_box":self.bounding_box.map(|b| vec![b.0,b.1,b.2,b.3]),
        })
    }
}

pub fn open_image(body: &[u8], label: &str) -> RenderResult<RgbaImage> {
    if body.is_empty() || body.len() > MAX_DIFF_INPUT_BYTES {
        return Err(RenderError::new(
            "diff_input_invalid",
            format!("{label} must be a non-empty image no larger than 20 MiB."),
            413,
            false,
        ));
    }
    let image = image::load_from_memory(body).map_err(|_| {
        RenderError::new(
            "diff_input_invalid",
            format!("{label} is not a safe supported image."),
            422,
            false,
        )
    })?;
    if image.width() as u64 * image.height() as u64 > MAX_DIFF_PIXELS {
        return Err(RenderError::new(
            "diff_pixel_limit_exceeded",
            "Visual diff input exceeds the pixel limit.",
            413,
            false,
        ));
    }
    Ok(image.to_rgba8())
}
pub fn validate_image(body: &[u8], label: &str) -> RenderResult<()> {
    open_image(body, label).map(|_| ())
}

fn premultiplied(p: Rgba<u8>) -> [u16; 4] {
    let a = p[3] as u16;
    [
        (p[0] as u16 * a) / 255,
        (p[1] as u16 * a) / 255,
        (p[2] as u16 * a) / 255,
        a,
    ]
}

pub fn compare_images(
    baseline_body: &[u8],
    current_body: &[u8],
    pixel_threshold: u8,
    max_difference_ratio: f64,
) -> RenderResult<VisualDiff> {
    if !(0.0..=1.0).contains(&max_difference_ratio) {
        return Err(RenderError::new(
            "diff_options_invalid",
            "max_difference_ratio must be between 0 and 1",
            422,
            false,
        ));
    }
    let baseline = open_image(baseline_body, "baseline")?;
    let current = open_image(current_body, "current")?;
    if baseline.dimensions() != current.dimensions() {
        return Err(RenderError::new("diff_dimensions_mismatch", "Baseline and current images must have identical dimensions.", 422, false).details(json!({"baseline":[baseline.width(),baseline.height()],"current":[current.width(),current.height()]})));
    }
    let (width, height) = baseline.dimensions();
    let total = width as u64 * height as u64;
    let mut changed = 0u64;
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    let mut visualization = current.clone();
    for y in 0..height {
        for x in 0..width {
            let a = premultiplied(*baseline.get_pixel(x, y));
            let b = premultiplied(*current.get_pixel(x, y));
            let different =
                (0..4).any(|channel| a[channel].abs_diff(b[channel]) > pixel_threshold as u16);
            if different {
                changed += 1;
                bounds = Some(match bounds {
                    None => (x, y, x + 1, y + 1),
                    Some((left, top, right, bottom)) => {
                        (left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1))
                    }
                });
                // Draw the same translucent hot-pink overlay used by Pillow's
                // alpha_composite (source-over, overlay alpha 180/255).
                let dst = *visualization.get_pixel(x, y);
                let sa = 180u32;
                let da = dst[3] as u32;
                let out_a = sa + (da * (255 - sa) + 127) / 255;
                let mut out = [255u8, 0, 140, 0u8];
                if out_a != 0 {
                    for channel in 0..3 {
                        let sc = [255u32, 0, 140][channel];
                        let dc = dst[channel] as u32;
                        let value = (sc * sa + dc * da * (255 - sa) / 255) / out_a;
                        out[channel] = value.min(255) as u8;
                    }
                    out[3] = out_a.min(255) as u8;
                }
                visualization.put_pixel(x, y, Rgba(out));
            }
        }
    }
    if let Some((left, top, right, bottom)) = bounds {
        // Pillow's rectangle is inclusive on both endpoints and width=2 expands
        // inward/outward around the bounding box. Draw the two-pixel yellow edge.
        for thickness in 0..2u32 {
            let x0 = left.saturating_sub(thickness);
            let y0 = top.saturating_sub(thickness);
            let x1 = (right - 1 + thickness).min(width - 1);
            let y1 = (bottom - 1 + thickness).min(height - 1);
            for x in x0..=x1 {
                visualization.put_pixel(x, y0, Rgba([255, 255, 0, 255]));
                visualization.put_pixel(x, y1, Rgba([255, 255, 0, 255]));
            }
            for y in y0..=y1 {
                visualization.put_pixel(x0, y, Rgba([255, 255, 0, 255]));
                visualization.put_pixel(x1, y, Rgba([255, 255, 0, 255]));
            }
        }
    }
    let mut diff_png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut diff_png)
        .write_image(
            &visualization,
            width,
            height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| {
            RenderError::internal(format!("diff visualization could not be encoded: {e}"))
        })?;
    let ratio = if total == 0 {
        0.0
    } else {
        changed as f64 / total as f64
    };
    Ok(VisualDiff {
        changed_pixels: changed,
        total_pixels: total,
        ratio,
        passed: ratio <= max_difference_ratio,
        bounding_box: bounds,
        diff_png,
    })
}

pub fn create_diff_bundle(result: &VisualDiff) -> RenderResult<Vec<u8>> {
    let report = serde_json::to_string_pretty(&result.report())
        .map_err(|e| RenderError::internal(e.to_string()))?
        + "\n";
    write_zip(&[
        ("report.json".into(), report.into_bytes()),
        ("diff.png".into(), result.diff_png.clone()),
    ])
}

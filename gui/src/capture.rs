//! Capture requests against the ViperCapture HTTP service.

use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone)]
pub struct CaptureSpec {
    pub url: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub full_page: bool,
    pub delay_ms: u32,
}

#[derive(Clone)]
pub struct CaptureOutcome {
    pub file: PathBuf,
    pub media_type: String,
    pub elapsed_ms: f64,
    pub bytes: usize,
    pub url: String,
    pub format: String,
}

pub fn render(spec: &CaptureSpec, dir: &Path) -> Result<CaptureOutcome, String> {
    let payload = json!({
        "url": spec.url,
        "output": spec.format,
        "full_page": spec.full_page,
        "viewport": {"width": spec.width, "height": spec.height},
        "wait_for": {"delay_ms": spec.delay_ms},
    });
    let start = Instant::now();
    let response = ureq::post("http://127.0.0.1:8787/v1/render")
        .header("content-type", "application/json")
        .send_json(&payload)
        .map_err(|e| match e {
            ureq::Error::StatusCode(code) => {
                format!("The server rejected the capture with HTTP {code}.")
            }
            _ => "The ViperCapture server is unreachable.".to_string(),
        })?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let media_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .to_string();
    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .read_to_end(&mut body)
        .map_err(|e| format!("The response could not be read: {e}"))?;
    use std::io::Read as _;
    let extension = match spec.format.as_str() {
        "jpeg" => "jpg",
        "markdown" => "md",
        "metadata" => "json",
        other => other,
    };
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("The capture directory could not be created: {e}"))?;
    let timestamp = chrono_timestamp();
    let file = dir.join(format!("capture-{timestamp}.{extension}"));
    std::fs::write(&file, &body).map_err(|e| format!("The capture could not be saved: {e}"))?;
    Ok(CaptureOutcome {
        file,
        media_type,
        elapsed_ms,
        bytes: body.len(),
        url: spec.url.clone(),
        format: spec.format.clone(),
    })
}

fn chrono_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

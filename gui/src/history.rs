//! Capture history persisted next to the capture files.

use crate::capture::CaptureOutcome;
use std::path::{Path, PathBuf};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct CaptureRecord {
    pub id: String,
    pub label: String,
    pub file: PathBuf,
    pub is_image: bool,
}

impl CaptureRecord {
    pub fn from_outcome(outcome: &CaptureOutcome) -> Self {
        let host = outcome
            .url
            .split("://")
            .nth(1)
            .unwrap_or(&outcome.url)
            .split('/')
            .next()
            .unwrap_or("capture")
            .to_string();
        Self {
            id: outcome
                .file
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            label: format!("{} · {}", host, outcome.format),
            file: outcome.file.clone(),
            is_image: outcome.media_type.starts_with("image/"),
        }
    }
}

pub fn captures_dir() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|dirs| dirs.picture_dir().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ViperCapture")
}

fn index_file(dir: &Path) -> PathBuf {
    dir.join("history.json")
}

pub fn load(dir: &Path) -> Vec<CaptureRecord> {
    let Ok(text) = std::fs::read_to_string(index_file(dir)) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn persist(dir: &Path, records: &[CaptureRecord]) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    if let Ok(text) = serde_json::to_string(records) {
        let _ = std::fs::write(index_file(dir), text);
    }
}

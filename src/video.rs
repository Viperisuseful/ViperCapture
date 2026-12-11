//! Video encoding pipeline: FFmpeg-driven trimming, transcoding, and
//! synthetic scrolling videos, ported from the Python implementation.

use crate::error::{RenderError, RenderResult};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

const VPX_QUALITY: &[&str] = &["-deadline", "realtime", "-cpu-used", "4", "-crf", "12"];
const H264_QUALITY: &[&str] = &["-preset", "fast"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VideoFormat {
    Webm,
    Mp4,
    Gif,
}

fn bitrate_args(mbps: u32) -> Vec<String> {
    vec![
        "-b:v".into(),
        format!("{mbps}M"),
        "-maxrate".into(),
        format!("{mbps}M"),
        "-bufsize".into(),
        format!("{}M", mbps * 2),
    ]
}

#[derive(Clone)]
struct HardwareEncoder {
    name: &'static str,
    filter: &'static str,
    global_args: &'static [&'static str],
    options: &'static [&'static str],
}

fn hardware_encoders(format: VideoFormat) -> &'static [HardwareEncoder] {
    const VAAPI_ARGS: &[&str] = &[
        "-init_hw_device",
        "vaapi=vipercapture_vaapi",
        "-filter_hw_device",
        "vipercapture_vaapi",
    ];
    const MP4: &[HardwareEncoder] = &[
        HardwareEncoder {
            name: "h264_nvenc",
            filter: "format=nv12",
            global_args: &[],
            options: &["-preset", "p4", "-tune", "hq"],
        },
        HardwareEncoder {
            name: "h264_amf",
            filter: "format=nv12",
            global_args: &[],
            options: &["-quality", "quality"],
        },
        HardwareEncoder {
            name: "h264_qsv",
            filter: "format=nv12",
            global_args: &[],
            options: &["-preset", "fast"],
        },
        HardwareEncoder {
            name: "h264_videotoolbox",
            filter: "format=nv12",
            global_args: &[],
            options: &["-realtime", "true"],
        },
        HardwareEncoder {
            name: "h264_mf",
            filter: "format=nv12",
            global_args: &[],
            options: &["-hw_encoding", "1", "-quality", "80"],
        },
        HardwareEncoder {
            name: "h264_vaapi",
            filter: "format=nv12,hwupload",
            global_args: VAAPI_ARGS,
            options: &[],
        },
    ];
    const WEBM: &[HardwareEncoder] = &[
        HardwareEncoder {
            name: "vp9_qsv",
            filter: "format=nv12",
            global_args: &[],
            options: &["-preset", "fast"],
        },
        HardwareEncoder {
            name: "vp9_vaapi",
            filter: "format=nv12,hwupload",
            global_args: VAAPI_ARGS,
            options: &[],
        },
        HardwareEncoder {
            name: "av1_nvenc",
            filter: "format=nv12",
            global_args: &[],
            options: &["-preset", "p4", "-tune", "hq"],
        },
        HardwareEncoder {
            name: "av1_amf",
            filter: "format=nv12",
            global_args: &[],
            options: &["-quality", "quality"],
        },
        HardwareEncoder {
            name: "av1_qsv",
            filter: "format=nv12",
            global_args: &[],
            options: &["-preset", "fast"],
        },
        HardwareEncoder {
            name: "av1_videotoolbox",
            filter: "format=nv12",
            global_args: &[],
            options: &["-realtime", "true"],
        },
        HardwareEncoder {
            name: "av1_vaapi",
            filter: "format=nv12,hwupload",
            global_args: VAAPI_ARGS,
            options: &[],
        },
    ];
    match format {
        VideoFormat::Mp4 => MP4,
        VideoFormat::Webm => WEBM,
        VideoFormat::Gif => &[],
    }
}

pub fn ffmpeg_executable() -> RenderResult<PathBuf> {
    if let Ok(configured) = std::env::var("VIPERCAPTURE_FFMPEG") {
        let candidate = PathBuf::from(&configured);
        if candidate.is_file() {
            return Ok(candidate);
        }
        return Err(RenderError::new(
            "video_encoder_unavailable",
            "VIPERCAPTURE_FFMPEG does not point to an executable file.",
            503,
            false,
        ));
    }
    if let Some(installed) = which() {
        return Ok(installed);
    }
    if let Ok(bundled) = std::env::var("VIPERCAPTURE_BUNDLED_FFMPEG") {
        let candidate = PathBuf::from(&bundled);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(RenderError::new(
        "video_encoder_unavailable",
        "A full FFmpeg executable is unavailable. Install FFmpeg on PATH or set VIPERCAPTURE_FFMPEG.",
        503,
        false,
    ))
}

fn which() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("ffmpeg");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn ffmpeg_has_encoder(ffmpeg: &Path, name: &str) -> bool {
    static CACHE: OnceLock<std::sync::Mutex<std::collections::HashMap<String, bool>>> =
        OnceLock::new();
    let cache_key = format!("{}:{name}", ffmpeg.display());
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(found) = cache.lock().ok().and_then(|c| c.get(&cache_key).copied()) {
        return found;
    }
    let output = std::process::Command::new(ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    let found = output
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains(name));
    if let Ok(mut guard) = cache.lock() {
        guard.insert(cache_key, found);
    }
    found
}

fn probe_hardware_encoder(ffmpeg: &Path, format: VideoFormat) -> Option<HardwareEncoder> {
    // The probe encodes a test frame per candidate encoder — far too
    // expensive to repeat on every render, and the answer cannot change
    // while the process lives.
    static CACHE: OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Option<HardwareEncoder>>>,
    > = OnceLock::new();
    let cache_key = format!("{}:{format:?}", ffmpeg.display());
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(found) = cache.lock().ok().and_then(|c| c.get(&cache_key).cloned()) {
        return found;
    }
    let probed = probe_hardware_encoder_uncached(ffmpeg, format);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(cache_key, probed.clone());
    }
    probed
}

fn probe_hardware_encoder_uncached(ffmpeg: &Path, format: VideoFormat) -> Option<HardwareEncoder> {
    for encoder in hardware_encoders(format) {
        if !ffmpeg_has_encoder(ffmpeg, encoder.name) {
            continue;
        }
        let mut command = std::process::Command::new(ffmpeg);
        command.args(["-hide_banner", "-loglevel", "error"]);
        command.args(encoder.global_args);
        command.args([
            "-f",
            "lavfi",
            "-i",
            "color=size=128x128:rate=1",
            "-frames:v",
            "1",
            "-vf",
            encoder.filter,
            "-c:v",
            encoder.name,
        ]);
        command.args(encoder.options);
        command.args(bitrate_args(12));
        command.args(["-f", "null", "-"]);
        let output = command.stdout(Stdio::null()).stderr(Stdio::null()).output();
        if output.is_ok_and(|o| o.status.success()) {
            return Some(encoder.clone());
        }
    }
    None
}

/// Run ffmpeg to completion with a hard timeout. `kill_on_drop` matters here:
/// the synchronous version used to abandon the blocking task on timeout,
/// leaving the encoder running — and racing the fallback encode, which writes
/// the same output file.
async fn run_process(args: &[String], timeout_secs: u64) -> (i32, Vec<u8>) {
    if args.is_empty() {
        return (-1, Vec::new());
    }
    let child = tokio::process::Command::new(&args[0])
        .args(&args[1..])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let child = match child {
        Ok(child) => child,
        Err(_) => return (-1, Vec::new()),
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        child.wait_with_output(),
    )
    .await;
    match result {
        Ok(Ok(output)) => (output.status.code().unwrap_or(-1), output.stderr),
        _ => (-1, Vec::new()),
    }
}

async fn webm_duration_ms(ffmpeg: &Path, path: &Path) -> RenderResult<i64> {
    let args = vec![
        ffmpeg.to_string_lossy().to_string(),
        "-hide_banner".into(),
        "-i".into(),
        path.to_string_lossy().to_string(),
    ];
    let (_, stderr) = run_process(&args, 10).await;
    let text = String::from_utf8_lossy(&stderr);
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"Duration:\s*(\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?").unwrap()
    });
    let Some(caps) = re.captures(&text) else {
        return Err(RenderError::new(
            "video_duration_unavailable",
            "The encoded WebM duration could not be verified.",
            502,
            true,
        ));
    };
    let hours: i64 = caps[1].parse().unwrap_or(0);
    let minutes: i64 = caps[2].parse().unwrap_or(0);
    let seconds: i64 = caps[3].parse().unwrap_or(0);
    let frac: i64 = caps
        .get(4)
        .map(|m| {
            let digits = m.as_str();
            let scaled = format!("{:0<3}", &digits[..digits.len().min(3)]);
            scaled[..3].parse().unwrap_or(0)
        })
        .unwrap_or(0);
    Ok(((hours * 60 + minutes) * 60 + seconds) * 1000 + frac)
}

pub async fn trim_webm(
    source: &Path,
    destination: &Path,
    duration_ms: u32,
    fps: u32,
    bitrate_mbps: u32,
    hardware: bool,
) -> RenderResult<i64> {
    let ffmpeg = ffmpeg_executable()?;
    let source_duration = webm_duration_ms(&ffmpeg, source).await?;
    let start_ms = (source_duration - duration_ms as i64).max(0);
    let encoder = if hardware {
        probe_hardware_encoder(&ffmpeg, VideoFormat::Webm)
    } else {
        None
    };
    let software: Vec<String> = {
        let mut v = vec!["-vf".into(), format!("fps={fps}")];
        v.push("-c:v".into());
        v.push("libvpx".into());
        v.extend(VPX_QUALITY.iter().map(|s| s.to_string()));
        v.extend(bitrate_args(bitrate_mbps));
        v
    };
    let mut input_args = vec![
        ffmpeg.to_string_lossy().to_string(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ss".into(),
        format!("{:.3}", start_ms as f64 / 1000.0),
        "-i".into(),
        source.to_string_lossy().to_string(),
        "-t".into(),
        format!("{:.3}", duration_ms as f64 / 1000.0),
        "-an".into(),
    ];
    let encoding: Vec<String> = if let Some(hw) = &encoder {
        let mut v = vec!["-vf".into(), format!("fps={fps},{}", hw.filter)];
        v.push("-c:v".into());
        v.push(hw.name.into());
        v.extend(hw.options.iter().map(|s| s.to_string()));
        v.extend(bitrate_args(bitrate_mbps));
        v
    } else {
        software.clone()
    };
    let mut command = vec![
        ffmpeg.to_string_lossy().to_string(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
    ];
    if let Some(hw) = &encoder {
        command.extend(hw.global_args.iter().map(|s| s.to_string()));
    }
    command.extend(input_args[4..].iter().cloned());
    command.extend(encoding);
    command.push("-y".into());
    command.push(destination.to_string_lossy().to_string());
    let (mut returncode, _) = run_process(&command, 45).await;
    if returncode != 0 && encoder.is_some() {
        input_args.extend(software);
        input_args.push("-y".into());
        input_args.push(destination.to_string_lossy().to_string());
        let (rc, _) = run_process(&input_args, 45).await;
        returncode = rc;
    }
    if returncode != 0 {
        return Err(RenderError::new(
            "video_encode_failed",
            "The requested WebM recording window could not be encoded.",
            502,
            true,
        ));
    }
    webm_duration_ms(&ffmpeg, destination).await
}

pub async fn transcode_video(
    source: &Path,
    destination: &Path,
    format: VideoFormat,
    fps: u32,
    bitrate_mbps: u32,
    hardware: bool,
) -> RenderResult<()> {
    let ffmpeg = ffmpeg_executable()?;
    let encoder = if hardware && format == VideoFormat::Mp4 {
        probe_hardware_encoder(&ffmpeg, format)
    } else {
        None
    };
    let mut software_encoding: Vec<String> = Vec::new();
    let encoding: Vec<String> = match format {
        VideoFormat::Mp4 => {
            if encoder.is_none() && !ffmpeg_has_encoder(&ffmpeg, "libx264") {
                return Err(RenderError::new(
                    "video_encoder_unavailable",
                    "This FFmpeg build cannot encode MP4 with libx264.",
                    503,
                    false,
                ));
            }
            software_encoding = {
                let mut v = vec![
                    "-vf".into(),
                    format!("fps={fps},pad=ceil(iw/2)*2:ceil(ih/2)*2"),
                ];
                v.push("-c:v".into());
                v.push("libx264".into());
                v.extend(H264_QUALITY.iter().map(|s| s.to_string()));
                v.extend(bitrate_args(bitrate_mbps));
                v.extend([
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                ]);
                v
            };
            if let Some(hw) = &encoder {
                let mut v = vec![
                    "-vf".into(),
                    format!("fps={fps},pad=ceil(iw/2)*2:ceil(ih/2)*2,{}", hw.filter),
                ];
                v.push("-c:v".into());
                v.push(hw.name.into());
                v.extend(hw.options.iter().map(|s| s.to_string()));
                v.extend(bitrate_args(bitrate_mbps));
                v.extend([
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                ]);
                v
            } else {
                software_encoding.clone()
            }
        }
        VideoFormat::Gif => {
            let filters = format!(
                "fps={fps},split[frames][palette_input];[palette_input]palettegen=stats_mode=diff[palette];[frames][palette]paletteuse=dither=sierra2_4a"
            );
            vec![
                "-filter_complex".into(),
                filters,
                "-loop".into(),
                "0".into(),
            ]
        }
        VideoFormat::Webm => return Ok(()),
    };
    let mut command = vec![
        ffmpeg.to_string_lossy().to_string(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
    ];
    if let Some(hw) = &encoder {
        command.extend(hw.global_args.iter().map(|s| s.to_string()));
    }
    command.extend(["-i".into(), source.to_string_lossy().to_string()]);
    command.extend(encoding);
    command.push("-y".into());
    command.push(destination.to_string_lossy().to_string());
    let (mut returncode, _) = run_process(&command, 45).await;
    if returncode != 0 && encoder.is_some() {
        let mut fallback = vec![
            ffmpeg.to_string_lossy().to_string(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-i".into(),
            source.to_string_lossy().to_string(),
        ];
        fallback.extend(software_encoding);
        fallback.push("-y".into());
        fallback.push(destination.to_string_lossy().to_string());
        let (rc, _) = run_process(&fallback, 45).await;
        returncode = rc;
    }
    if returncode != 0 {
        return Err(RenderError::new(
            "video_encode_failed",
            format!(
                "The requested {} could not be encoded.",
                match format {
                    VideoFormat::Mp4 => "MP4",
                    VideoFormat::Gif => "GIF",
                    VideoFormat::Webm => "WebM",
                }
            ),
            502,
            true,
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn encode_scrolling_media(
    source: &Path,
    destination: &Path,
    format: VideoFormat,
    width: u32,
    height: u32,
    duration_ms: u32,
    fps: u32,
    bitrate_mbps: u32,
    transparent: bool,
    hardware: bool,
) -> RenderResult<()> {
    let ffmpeg = ffmpeg_executable()?;
    let duration = duration_ms as f64 / 1000.0;
    let frame_count = ((fps as f64) * duration).ceil().max(1.0) as u32;
    let progress = if frame_count == 1 {
        "1".to_string()
    } else {
        format!("min(n/{},1)", frame_count - 1)
    };
    let background = if transparent { "black@0" } else { "black" };
    let mut frames = format!(
        "scale='min(iw,{width})':-2:flags=lanczos,pad={width}:'max(ih,{height})':(ow-iw)/2:0:color={background},crop={width}:{height}:0:'(ih-oh)*{progress}',fps={fps},format={}",
        if transparent { "rgba" } else { "rgb24" }
    );
    if format == VideoFormat::Mp4 {
        frames += ",pad=ceil(iw/2)*2:ceil(ih/2)*2:color=black";
    }
    let encoder =
        if hardware && !transparent && matches!(format, VideoFormat::Webm | VideoFormat::Mp4) {
            probe_hardware_encoder(&ffmpeg, format)
        } else {
            None
        };
    let mut software_encoding: Vec<String> = Vec::new();
    let encoding: Vec<String> = match format {
        VideoFormat::Gif => {
            let filters = format!(
                "{frames},split[frames][palette_input];[palette_input]palettegen=reserve_transparent={}[palette];[frames][palette]paletteuse=alpha_threshold=128",
                if transparent { 1 } else { 0 }
            );
            vec![
                "-filter_complex".into(),
                filters,
                "-loop".into(),
                "0".into(),
            ]
        }
        VideoFormat::Webm => {
            let encoder_name = if transparent { "libvpx-vp9" } else { "libvpx" };
            if encoder.is_none() && !ffmpeg_has_encoder(&ffmpeg, encoder_name) {
                return Err(RenderError::new(
                    "video_encoder_unavailable",
                    format!("This FFmpeg build cannot encode WebM with {encoder_name}."),
                    503,
                    false,
                ));
            }
            software_encoding = {
                let mut v = vec!["-vf".into(), frames.clone()];
                v.push("-c:v".into());
                v.push(encoder_name.into());
                v.extend(VPX_QUALITY.iter().map(|s| s.to_string()));
                v.extend(bitrate_args(bitrate_mbps));
                v.extend([
                    "-pix_fmt".into(),
                    if transparent {
                        "yuva420p".into()
                    } else {
                        "yuv420p".into()
                    },
                ]);
                v
            };
            if let Some(hw) = &encoder {
                let mut v = vec!["-vf".into(), format!("{frames},{}", hw.filter)];
                v.push("-c:v".into());
                v.push(hw.name.into());
                v.extend(hw.options.iter().map(|s| s.to_string()));
                v.extend(bitrate_args(bitrate_mbps));
                v.extend(["-pix_fmt".into(), "yuv420p".into()]);
                v
            } else {
                software_encoding.clone()
            }
        }
        VideoFormat::Mp4 => {
            if encoder.is_none() && !ffmpeg_has_encoder(&ffmpeg, "libx264") {
                return Err(RenderError::new(
                    "video_encoder_unavailable",
                    "This FFmpeg build cannot encode MP4 with libx264.",
                    503,
                    false,
                ));
            }
            software_encoding = {
                let mut v = vec!["-vf".into(), frames.clone()];
                v.push("-c:v".into());
                v.push("libx264".into());
                v.extend(H264_QUALITY.iter().map(|s| s.to_string()));
                v.extend(bitrate_args(bitrate_mbps));
                v.extend([
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                ]);
                v
            };
            if let Some(hw) = &encoder {
                let mut v = vec!["-vf".into(), format!("{frames},{}", hw.filter)];
                v.push("-c:v".into());
                v.push(hw.name.into());
                v.extend(hw.options.iter().map(|s| s.to_string()));
                v.extend(bitrate_args(bitrate_mbps));
                v.extend([
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                    "-movflags".into(),
                    "+faststart".into(),
                ]);
                v
            } else {
                software_encoding.clone()
            }
        }
    };
    let mut command = vec![
        ffmpeg.to_string_lossy().to_string(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
    ];
    if let Some(hw) = &encoder {
        command.extend(hw.global_args.iter().map(|s| s.to_string()));
    }
    command.extend([
        "-loop".into(),
        "1".into(),
        "-framerate".into(),
        fps.to_string(),
        "-t".into(),
        format!("{duration:.3}"),
        "-i".into(),
        source.to_string_lossy().to_string(),
    ]);
    command.extend(encoding);
    command.push("-y".into());
    command.push(destination.to_string_lossy().to_string());
    let (mut returncode, _) = run_process(&command, 45).await;
    if returncode != 0 && encoder.is_some() && !software_encoding.is_empty() {
        let mut fallback = vec![
            ffmpeg.to_string_lossy().to_string(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-loop".into(),
            "1".into(),
            "-framerate".into(),
            fps.to_string(),
            "-t".into(),
            format!("{duration:.3}"),
            "-i".into(),
            source.to_string_lossy().to_string(),
        ];
        fallback.extend(software_encoding);
        fallback.push("-y".into());
        fallback.push(destination.to_string_lossy().to_string());
        let (rc, _) = run_process(&fallback, 45).await;
        returncode = rc;
    }
    if returncode != 0 {
        return Err(RenderError::new(
            "video_encode_failed",
            format!(
                "The requested scrolling {} could not be encoded.",
                match format {
                    VideoFormat::Mp4 => "MP4",
                    VideoFormat::Gif => "GIF",
                    VideoFormat::Webm => "WebM",
                }
            ),
            502,
            true,
        ));
    }
    Ok(())
}

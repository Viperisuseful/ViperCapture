use crate::contract::RenderRequest;
use serde_json::{Value, json};
use std::collections::HashMap;

fn boolean(value: Option<&str>, default: bool) -> Result<bool, String> {
    let Some(value) = value else {
        return Ok(default);
    };
    let lower = value.to_ascii_lowercase();
    if matches!(lower.as_str(), "1" | "true" | "yes") {
        return Ok(true);
    }
    if matches!(lower.as_str(), "0" | "false" | "no") {
        return Ok(false);
    }
    Err(format!("invalid boolean value: {value}"))
}

pub fn screenshotone_request(query: &HashMap<String, String>) -> Result<RenderRequest, String> {
    const ALLOWED: &[&str] = &[
        "access_key",
        "url",
        "format",
        "viewport_width",
        "viewport_height",
        "device_scale_factor",
        "full_page",
        "selector",
        "delay",
        "block_ads",
        "block_cookie_banners",
        "dark_mode",
        "reduced_motion",
        "cache",
        "image_quality",
    ];
    let mut unknown: Vec<_> = query
        .keys()
        .filter(|key| !ALLOWED.contains(&key.as_str()))
        .cloned()
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        return Err(format!(
            "unsupported ScreenshotOne options: {}",
            unknown.join(", ")
        ));
    }
    let url = query
        .get("url")
        .ok_or_else(|| "url is required".to_string())?;
    let output = match query.get("format").map(String::as_str).unwrap_or("png") {
        "jpg" => "jpeg",
        value => value,
    };
    let selector = query.get("selector");
    let full_page = boolean(
        query.get("full_page").map(String::as_str),
        selector.is_none(),
    )?;
    let width = query
        .get("viewport_width")
        .map(|v| {
            v.parse::<u32>()
                .map_err(|_| "viewport_width must be an integer".to_string())
        })
        .transpose()?
        .unwrap_or(1280);
    let height = query
        .get("viewport_height")
        .map(|v| {
            v.parse::<u32>()
                .map_err(|_| "viewport_height must be an integer".to_string())
        })
        .transpose()?
        .unwrap_or(720);
    let scale = query
        .get("device_scale_factor")
        .map(|v| {
            v.parse::<f64>()
                .map_err(|_| "device_scale_factor must be a number".to_string())
        })
        .transpose()?
        .unwrap_or(1.0);
    let delay = query
        .get("delay")
        .map(|v| {
            v.parse::<f64>()
                .map_err(|_| "delay must be a number".to_string())
        })
        .transpose()?
        .unwrap_or(0.0);
    let document = json!({
        "url":url,
        "output":output,
        "viewport":{"width":width,"height":height,"device_scale_factor":scale},
        "full_page":full_page,
        "selector":selector,
        "wait_for":{"delay_ms":(delay*1000.0) as u32},
        "cleanup":{"block_ads":boolean(query.get("block_ads").map(String::as_str),false)?,"consent_mode":if boolean(query.get("block_cookie_banners").map(String::as_str),false)? {"hide"} else {"none"}},
        "environment":{"color_scheme":if boolean(query.get("dark_mode").map(String::as_str),false)? {Value::String("dark".into())} else {Value::Null},"reduced_motion":if boolean(query.get("reduced_motion").map(String::as_str),false)? {Value::String("reduce".into())} else {Value::Null}},
        "cache":boolean(query.get("cache").map(String::as_str),false)?,
        "image":{"quality":query.get("image_quality").map(|v| v.parse::<u32>().map_err(|_| "image_quality must be an integer".to_string())).transpose()?},
    });
    RenderRequest::validate_value(document).map_err(|e| e.0)
}

pub fn urlbox_request(document: Value) -> Result<RenderRequest, String> {
    let Some(mapping) = document.as_object() else {
        return Err("request body must be a JSON object".into());
    };
    let mut result = serde_json::Map::new();
    let mut viewport = serde_json::Map::new();
    for (key, value) in mapping {
        let alias = match key.as_str() {
            "width" => Some(("viewport", "width")),
            "height" => Some(("viewport", "height")),
            "retina" => Some(("viewport", "device_scale_factor")),
            "full_page" => Some(("root", "full_page")),
            "selector" => Some(("root", "selector")),
            "format" => Some(("root", "output")),
            "url" => Some(("root", "url")),
            "css" => Some(("root", "custom_css")),
            _ => None,
        };
        let Some((group, target)) = alias else {
            return Err(format!("unsupported Urlbox option: {key}"));
        };
        let mut value = value.clone();
        if key == "retina" {
            value = if value.as_bool().unwrap_or(false) {
                json!(2)
            } else {
                json!(1)
            };
        }
        if key == "format" && value.as_str() == Some("jpg") {
            value = json!("jpeg");
        }
        if group == "viewport" {
            viewport.insert(target.into(), value);
        } else {
            result.insert(target.into(), value);
        }
    }
    if !viewport.is_empty() {
        result.insert("viewport".into(), Value::Object(viewport));
    }
    if result.get("selector").is_some_and(|v| !v.is_null()) && !result.contains_key("full_page") {
        result.insert("full_page".into(), json!(false));
    }
    RenderRequest::validate_value(Value::Object(result)).map_err(|e| e.0)
}

use crate::error::{RenderError, RenderResult};
use serde_json::{Value, json};

pub const MAX_IMPORT_BYTES: usize = 5 * 1024 * 1024;

fn invalid() -> RenderError {
    RenderError::new(
        "session_import_invalid",
        "The browser session export does not match the selected format.",
        422,
        false,
    )
}
fn same_site(value: Option<&Value>) -> &'static str {
    let normalized = value
        .and_then(Value::as_str)
        .unwrap_or("Lax")
        .to_ascii_lowercase()
        .replace('_', "-");
    match normalized.as_str() {
        "strict" => "Strict",
        "lax" => "Lax",
        "none" => "None",
        "no-restriction" => "None",
        "unspecified" => "Lax",
        _ => "Lax",
    }
}
fn cookie(item: &Value, default_domain: Option<&str>) -> Result<Value, RenderError> {
    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
    let domain = item
        .get("domain")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| default_domain.map(str::to_string))
        .unwrap_or_default();
    if name.is_empty() || domain.is_empty() {
        return Err(invalid());
    }
    let raw = item.get("expires").or_else(|| item.get("expirationDate"));
    let mut expires = raw.and_then(Value::as_f64).unwrap_or(-1.0);
    if expires <= 0.0 {
        expires = -1.0;
    }
    let mut output = json!({
        "name":name,
        "value":item.get("value").map(|v|match v{Value::String(s)=>s.clone(),other=>other.to_string()}).unwrap_or_default(),
        "domain":domain,
        "path":item.get("path").and_then(Value::as_str).unwrap_or("/"),
        "expires":expires,
        "httpOnly":item.get("httpOnly").and_then(Value::as_bool).unwrap_or(false),
        "secure":item.get("secure").and_then(Value::as_bool).unwrap_or(false),
        "sameSite":same_site(item.get("sameSite")),
    });
    if let Some(partition) = item.get("partitionKey") {
        if !partition.is_string() || partition.as_str().unwrap_or_default().is_empty() {
            return Err(invalid());
        }
        output["partitionKey"] = partition.clone();
    }
    Ok(output)
}
fn parse_json(content: &str, playwright: bool) -> Result<Value, RenderError> {
    let document: Value = serde_json::from_str(content).map_err(|_| invalid())?;
    if playwright {
        let object = document.as_object().ok_or_else(invalid)?;
        let cookies = object
            .get("cookies")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        let origins = object
            .get("origins")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        let mut converted = Vec::new();
        for item in cookies {
            if !item.is_object() {
                return Err(invalid());
            }
            converted.push(cookie(item, None)?);
        }
        return Ok(json!({"cookies":converted,"origins":origins}));
    }
    let items = document.as_array().ok_or_else(invalid)?;
    let mut converted = Vec::new();
    for item in items {
        if !item.is_object() {
            return Err(invalid());
        }
        converted.push(cookie(item, None)?);
    }
    Ok(json!({"cookies":converted,"origins":[]}))
}
fn parse_netscape(content: &str) -> Result<Value, RenderError> {
    let mut cookies = Vec::new();
    for raw in content.lines() {
        let mut line = raw.trim_end_matches('\r').to_string();
        let http_only = line.starts_with("#HttpOnly_");
        if line.trim().is_empty() || (line.starts_with('#') && !http_only) {
            continue;
        }
        if http_only {
            line = line.trim_start_matches("#HttpOnly_").to_string();
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 7 {
            return Err(invalid());
        }
        let mut domain = parts[0].to_string();
        if parts[1].eq_ignore_ascii_case("true") && !domain.starts_with('.') {
            domain = format!(".{domain}");
        }
        cookies.push(json!({
            "name":parts[5],"value":parts[6],"domain":domain,"path":parts[2],
            "secure":parts[3].eq_ignore_ascii_case("true"),"httpOnly":http_only,
            "expires":parts[4].parse::<f64>().unwrap_or(-1.0),"sameSite":"Lax",
        }));
    }
    Ok(json!({"cookies":cookies,"origins":[]}))
}
fn parse_cookie_header(content: &str, origin: Option<&str>) -> Result<Value, RenderError> {
    let origin = origin.ok_or_else(invalid)?;
    let parsed = url::Url::parse(origin).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || parsed.username() != ""
        || parsed.password().is_some()
        || parsed.path() != "" && parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(invalid());
    }
    let domain = parsed.host_str().unwrap_or_default().to_string();
    let secure = parsed.scheme() == "https";
    let mut header = content.trim();
    if header.to_ascii_lowercase().starts_with("cookie:") {
        header = header[7..].trim();
    }
    let mut cookies = Vec::new();
    for pair in header.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((name, value)) = pair.split_once('=') else {
            return Err(invalid());
        };
        if name.trim().is_empty() {
            return Err(invalid());
        }
        cookies.push(json!({"name":name.trim(),"value":value.trim(),"domain":domain,"path":"/","expires":-1.0,"httpOnly":false,"secure":secure,"sameSite":"Lax"}));
    }
    if cookies.is_empty() {
        return Err(invalid());
    }
    Ok(json!({"cookies":cookies,"origins":[]}))
}
pub fn import_storage_state(
    content: &str,
    format_name: &str,
    origin: Option<&str>,
) -> RenderResult<Value> {
    if !matches!(
        format_name,
        "auto" | "playwright" | "cookies_json" | "netscape" | "cookie_header"
    ) {
        return Err(invalid());
    }
    if content.len() > MAX_IMPORT_BYTES {
        return Err(RenderError::new(
            "session_import_too_large",
            "Session import content may not exceed 5 MiB.",
            413,
            false,
        ));
    }
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    if content.trim().is_empty() {
        return Err(invalid());
    }
    let selected = if format_name == "auto" {
        let stripped = content.trim_start();
        if stripped.starts_with('{') {
            "playwright"
        } else if stripped.starts_with('[') {
            "cookies_json"
        } else if content.contains('\t') || stripped.starts_with("# Netscape") {
            "netscape"
        } else {
            "cookie_header"
        }
    } else {
        format_name
    };
    match selected {
        "playwright" => parse_json(content, true),
        "cookies_json" => parse_json(content, false),
        "netscape" => parse_netscape(content),
        _ => parse_cookie_header(content, origin),
    }
}

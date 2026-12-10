//! Privacy-preserving diagnostic capture: network events, HAR, WARC, and
//! trace redaction, ported from the Python implementation.

use crate::engine::write_zip;
use crate::error::{RenderError, RenderResult};
use serde_json::{Map, Value, json};
use std::io::Cursor;

pub const MAX_DIAGNOSTIC_EVENTS: usize = 500;
pub const MAX_HAR_HEADERS: usize = 64;
pub const MAX_HAR_HEADER_CHARS: usize = 4_096;

pub const DIAGNOSTIC_NETWORK_PRIVACY: &str = "Query strings, credentials, cookies, and bodies are omitted. Only allowlisted request and response header names keep their values; all other header values are redacted. URL-bearing header values have query strings, fragments, and matrix/path parameters removed, including relative URLs and unquoted Link/Refresh values. Content-Disposition filenames are redacted. Opaque validators such as ETag are retained. HTTP versions, mime types, and timings are retained when observed.";
pub const DIAGNOSTIC_HAR_COMPLETENESS: &str = "HTTP versions come from Chromium CDP Network.responseReceived when that session starts, and are backfilled from Resource Timing nextHopProtocol on every engine. Firefox and WebKit cannot use CDP, so HTTPS entries without Resource Timing stay httpVersion unknown.";

pub const PERFORMANCE_PROTOCOL_SCRIPT: &str = r#"() => {
  const protocols = {};
  for (const type of ["navigation", "resource"]) {
    for (const entry of performance.getEntriesByType(type)) {
      if (entry && entry.name && entry.nextHopProtocol) {
        protocols[entry.name] = entry.nextHopProtocol;
      }
    }
  }
  return protocols;
}"#;

fn strip_matrix_path(path: &str) -> String {
    path.split('/')
        .map(|segment| segment.split(';').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("/")
}

/// Lenient urlsplit-like parse: (scheme, hostname, explicit port, path).
fn split_url(value: &str) -> Result<(String, String, Option<u16>, String), ()> {
    let bytes = value.as_bytes();
    let mut scheme_end = usize::MAX;
    for (index, byte) in bytes.iter().enumerate() {
        let c = *byte as char;
        if c == ':' {
            if index == 0 {
                return Err(());
            }
            scheme_end = index;
            break;
        }
        if !(c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') {
            break;
        }
        if index == 0 && !c.is_ascii_alphabetic() {
            break;
        }
    }
    if scheme_end == usize::MAX || scheme_end == 0 || !bytes[0].is_ascii_alphabetic() {
        if !value.starts_with("//") && scheme_end == usize::MAX {
            return Err(());
        }
    }
    let (scheme, rest) = if scheme_end != usize::MAX {
        if !bytes[0].is_ascii_alphabetic() {
            return Err(());
        }
        (value[..scheme_end].to_string(), &value[scheme_end + 1..])
    } else {
        (String::new(), value)
    };
    let (authority, path_part) = if let Some(stripped) = rest.strip_prefix("//") {
        let end = stripped
            .find(|c| c == '/' || c == '?' || c == '#')
            .unwrap_or(stripped.len());
        (&stripped[..end], &stripped[end..])
    } else {
        ("", rest)
    };
    // Strip userinfo.
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let (hostname, port) = if hostport.starts_with('[') {
        let close = hostport.find(']').ok_or(())?;
        let host = &hostport[1..close];
        let remainder = &hostport[close + 1..];
        let port = if let Some(p) = remainder.strip_prefix(':') {
            if p.is_empty() {
                None
            } else {
                Some(p.parse::<u16>().map_err(|_| ())?)
            }
        } else if remainder.is_empty() {
            None
        } else {
            return Err(());
        };
        (host.to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((host, p)) if !p.is_empty() || hostport.ends_with(':') => {
                if p.is_empty() {
                    (host.to_string(), None)
                } else {
                    (host.to_string(), Some(p.parse::<u16>().map_err(|_| ())?))
                }
            }
            _ => (hostport.to_string(), None),
        }
    };
    // Path stops at the query or fragment.
    let end = path_part
        .find(|c| c == '?' || c == '#')
        .unwrap_or(path_part.len());
    Ok((
        scheme,
        hostname.to_lowercase(),
        port,
        path_part[..end].to_string(),
    ))
}

/// Retain useful routing context without leaking query strings or credentials.
pub fn diagnostic_url(value: &str) -> String {
    match split_url(value) {
        Ok((scheme, hostname, port, path)) => {
            let path = strip_matrix_path(&path);
            let path: String = path.chars().take(2_048).collect();
            let mut netloc = hostname;
            if let Some(port) = port {
                netloc.push_str(&format!(":{port}"));
            }
            let mut out = String::new();
            if !scheme.is_empty() {
                out.push_str(&scheme);
                out.push(':');
            }
            if !netloc.is_empty() {
                out.push_str("//");
                out.push_str(&netloc);
            }
            out.push_str(&path);
            out
        }
        Err(()) => "invalid-url".to_string(),
    }
}

pub const SAFE_HAR_HEADER_NAMES: &[&str] = &[
    "accept",
    "accept-ch",
    "accept-charset",
    "accept-encoding",
    "accept-language",
    "accept-ranges",
    "access-control-allow-credentials",
    "access-control-allow-headers",
    "access-control-allow-methods",
    "access-control-allow-origin",
    "access-control-expose-headers",
    "access-control-max-age",
    "access-control-request-headers",
    "access-control-request-method",
    "age",
    "allow",
    "alt-svc",
    "cache-control",
    "connection",
    "content-disposition",
    "content-encoding",
    "content-language",
    "content-length",
    "content-location",
    "content-range",
    "content-type",
    "cross-origin-embedder-policy",
    "cross-origin-opener-policy",
    "cross-origin-resource-policy",
    "date",
    "dnt",
    "etag",
    "expect",
    "expires",
    "host",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
    "keep-alive",
    "last-modified",
    "link",
    "location",
    "origin",
    "pragma",
    "priority",
    "range",
    "referer",
    "referrer-policy",
    "refresh",
    "retry-after",
    "sec-ch-ua",
    "sec-ch-ua-mobile",
    "sec-ch-ua-platform",
    "sec-fetch-dest",
    "sec-fetch-mode",
    "sec-fetch-site",
    "sec-fetch-user",
    "server",
    "strict-transport-security",
    "te",
    "timing-allow-origin",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "upgrade-insecure-requests",
    "user-agent",
    "vary",
    "x-content-type-options",
    "x-dns-prefetch-control",
    "x-frame-options",
    "x-permitted-cross-domain-policies",
    "x-requested-with",
    "x-robots-tag",
    "x-ua-compatible",
    "x-xss-protection",
];
const URL_BEARING_HAR_HEADERS: &[&str] =
    &["location", "content-location", "referer", "refresh", "link"];

fn sanitize_embedded_url(url: &str) -> String {
    let cleaned = url.trim().trim_matches(|c| c == '"' || c == '\'');
    let cleaned = cleaned.trim_end_matches(|c| c == '.' || c == ',' || c == ';' || c == ')');
    diagnostic_url(cleaned)
}

fn replace_embedded_urls(value: &str) -> String {
    let re = regex::Regex::new(r#"(?i)(https?://[^\s<>\"']+|//[^\s<>\"']+|/[^\s<>\"']+)"#).unwrap();
    re.replace_all(value, |caps: &regex::Captures| {
        sanitize_embedded_url(&caps[0])
    })
    .to_string()
}

fn sanitize_url_bearing_header(name: &str, value: &str) -> String {
    let sanitized = if name == "link" {
        let re = regex::Regex::new(r"<([^>]+)>").unwrap();
        re.replace_all(value, |caps: &regex::Captures| {
            format!("<{}>", sanitize_embedded_url(&caps[1]))
        })
        .to_string()
    } else if name == "refresh" {
        let re = regex::Regex::new(r"(?i)(url\s*=\s*)([^\s]+)").unwrap();
        re.replace_all(value, |caps: &regex::Captures| {
            format!("{}{}", &caps[1], sanitize_embedded_url(&caps[2]))
        })
        .to_string()
    } else {
        return sanitize_embedded_url(value);
    };
    let sanitized = replace_embedded_urls(&sanitized);
    if sanitized.contains('?') || sanitized.contains('#') {
        return "[redacted]".to_string();
    }
    sanitized
}

fn sanitize_content_disposition(value: &str) -> String {
    let re =
        regex::Regex::new(r#"(?i)(filename\*?)\s*=\s*(?:utf-8''[^\s;]+|"[^"]*"|[^\s;]+)"#).unwrap();
    re.replace_all(value, "$1=\"[redacted]\"").to_string()
}

pub fn redact_header_value(name: &str, value: &str) -> String {
    let lowered = name.to_lowercase();
    let clipped: String = value.chars().take(MAX_HAR_HEADER_CHARS).collect();
    if !SAFE_HAR_HEADER_NAMES.contains(&lowered.as_str()) {
        return "[redacted]".to_string();
    }
    if URL_BEARING_HAR_HEADERS.contains(&lowered.as_str()) {
        return sanitize_url_bearing_header(&lowered, &clipped);
    }
    if lowered == "content-disposition" {
        return sanitize_content_disposition(&clipped);
    }
    if clipped.contains("://") {
        return replace_embedded_urls(&clipped);
    }
    clipped
}

pub fn safe_har_headers(headers: &[(String, String)]) -> Vec<Value> {
    let mut output = Vec::new();
    for (name, value) in headers.iter().take(MAX_HAR_HEADERS) {
        if name.starts_with(':') {
            continue;
        }
        output.push(json!({"name": name, "value": redact_header_value(name, value)}));
    }
    output
}

pub fn har_http_version(protocol: Option<&str>, url: &str, headers: &[(String, String)]) -> String {
    if let Some(protocol) = protocol {
        let normalized = protocol.trim().to_lowercase();
        let mapped = match normalized.as_str() {
            "h2" | "h2c" | "http/2" | "http/2.0" => Some("HTTP/2"),
            "h3" | "http/3" | "quic" => Some("HTTP/3"),
            "http/1.1" => Some("HTTP/1.1"),
            "http/1.0" | "http/1" => Some("HTTP/1.0"),
            "http/0.9" => Some("HTTP/0.9"),
            _ => None,
        };
        if let Some(version) = mapped {
            return version.to_string();
        }
        if normalized.starts_with("h3") {
            return "HTTP/3".to_string();
        }
        if let Some(rest) = normalized.strip_prefix("http/") {
            return format!("HTTP/{rest}");
        }
        if protocol.trim().to_uppercase().starts_with("HTTP/") {
            return protocol.trim().to_uppercase();
        }
    }
    if headers.iter().any(|(name, _)| name.starts_with(':')) {
        return "HTTP/2".to_string();
    }
    let scheme = split_url(url)
        .map(|(scheme, _, _, _)| scheme)
        .unwrap_or_default();
    if scheme == "http" {
        return "HTTP/1.1".to_string();
    }
    "unknown".to_string()
}

pub fn mime_type_from_headers(headers: &[(String, String)]) -> String {
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-type") {
            return value.split(';').next().unwrap_or("").trim().to_string();
        }
    }
    String::new()
}

fn header_map_value<'a>(headers: &'a [(String, String)], header_name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(header_name))
        .map(|(_, value)| value.as_str())
}

pub fn content_size_from_headers(headers: &[(String, String)]) -> i64 {
    header_map_value(headers, "content-length")
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|size| *size >= 0)
        .unwrap_or(-1)
}

fn content_encoding_from_headers(headers: &[(String, String)]) -> String {
    header_map_value(headers, "content-encoding")
        .unwrap_or("")
        .trim()
        .to_string()
}

fn content_encoding_is_compressed(encoding: &str) -> bool {
    encoding
        .split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .any(|token| token.to_lowercase() != "identity")
}

/// HAR content.size is decoded length; Content-Length is encoded when compressed.
pub fn decoded_content_size(headers: &[(String, String)]) -> i64 {
    if content_encoding_is_compressed(&content_encoding_from_headers(headers)) {
        return -1;
    }
    content_size_from_headers(headers)
}

fn har_timing_delta(end: Option<f64>, start: Option<f64>) -> f64 {
    match (end, start) {
        (Some(end), Some(start)) if end >= 0.0 && start >= 0.0 => (end - start).max(0.0),
        _ => -1.0,
    }
}

fn timing_value(timing: &Value, key: &str) -> Option<f64> {
    timing.get(key).and_then(Value::as_f64)
}

pub fn har_timings(timing: &Value) -> (f64, Value) {
    let dns = har_timing_delta(
        timing_value(timing, "domainLookupEnd"),
        timing_value(timing, "domainLookupStart"),
    );
    let connect = har_timing_delta(
        timing_value(timing, "connectEnd"),
        timing_value(timing, "connectStart"),
    );
    let ssl_start = timing_value(timing, "secureConnectionStart");
    let ssl = match ssl_start {
        Some(start) if start != -1.0 => {
            har_timing_delta(timing_value(timing, "connectEnd"), Some(start))
        }
        _ => -1.0,
    };
    let wait = har_timing_delta(
        timing_value(timing, "responseStart"),
        timing_value(timing, "requestStart"),
    );
    let receive = har_timing_delta(
        timing_value(timing, "responseEnd"),
        timing_value(timing, "responseStart"),
    );
    let blocked = match timing_value(timing, "domainLookupStart") {
        Some(start) if start != -1.0 => start.max(0.0),
        _ => -1.0,
    };
    fn rounded(value: f64) -> f64 {
        if value < 0.0 {
            -1.0
        } else {
            (value * 1000.0).round() / 1000.0
        }
    }
    let timings = json!({
        "blocked": rounded(blocked),
        "dns": rounded(dns),
        "connect": rounded(connect),
        "ssl": rounded(ssl),
        "send": 0,
        "wait": rounded(wait),
        "receive": rounded(receive),
    });
    let mut total = 0.0;
    for key in ["blocked", "dns", "connect", "send", "wait", "receive"] {
        let value = timings[key].as_f64().unwrap_or(-1.0);
        if value > 0.0 {
            total += value;
        }
    }
    ((total * 1000.0).round() / 1000.0, timings)
}

/// Strip internal keys and sanitize URLs for publication.
pub fn public_network_events(events: &[Value]) -> Vec<Value> {
    let mut published = Vec::new();
    for event in events {
        let mut item = Map::new();
        if let Some(object) = event.as_object() {
            for (key, value) in object {
                if key.starts_with('_') {
                    continue;
                }
                item.insert(key.clone(), value.clone());
            }
        }
        if let Some(url) = item.get("url").and_then(Value::as_str).map(str::to_string) {
            item.insert("url".into(), json!(diagnostic_url(&url)));
        }
        if let Some(redirect) = item
            .get("redirect_url")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            if !redirect.is_empty() {
                item.insert("redirect_url".into(), json!(diagnostic_url(&redirect)));
            }
        }
        published.push(Value::Object(item));
    }
    published
}

pub fn apply_observed_http_versions(events: &mut [Value], protocols_by_url: &Map<String, Value>) {
    if events.is_empty() || protocols_by_url.is_empty() {
        return;
    }
    let mut indexed: Map<String, Value> = Map::new();
    for (url, protocol) in protocols_by_url {
        if url.is_empty() || protocol.as_str().is_none_or(str::is_empty) {
            continue;
        }
        indexed.insert(url.clone(), protocol.clone());
        indexed.insert(diagnostic_url(url), protocol.clone());
    }
    for event in events.iter_mut() {
        let current = event
            .get("http_version")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !current.is_empty() && current != "unknown" {
            continue;
        }
        let mut candidates: Vec<String> = Vec::new();
        if let Some(url) = event.get("url").and_then(Value::as_str) {
            if !url.is_empty() {
                candidates.push(url.to_string());
            }
        }
        if let Some(request_url) = event.get("_request_url").and_then(Value::as_str) {
            if !request_url.is_empty() {
                candidates.push(request_url.to_string());
            }
        }
        for candidate in candidates {
            let protocol = indexed
                .get(&candidate)
                .or_else(|| indexed.get(&diagnostic_url(&candidate)));
            if let Some(protocol) = protocol.and_then(Value::as_str) {
                event["http_version"] = json!(har_http_version(Some(protocol), &candidate, &[]));
                break;
            }
        }
    }
}

pub fn har_document(events: &[Value]) -> Vec<u8> {
    let mut entries = Vec::new();
    for event in public_network_events(events) {
        let (total, timings) = har_timings(event.get("timing").unwrap_or(&Value::Null));
        let http_version = event
            .get("http_version")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let mime_type = event.get("mime_type").and_then(Value::as_str).unwrap_or("");
        let content_size = event
            .get("content_size")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let body_size = event
            .get("body_size")
            .and_then(Value::as_i64)
            .unwrap_or(content_size);
        let request_headers = event.get("request_headers").cloned().unwrap_or(json!([]));
        let response_headers = event.get("response_headers").cloned().unwrap_or(json!([]));
        let redirect = event
            .get("redirect_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        entries.push(json!({
            "startedDateTime": event.get("timestamp").cloned().unwrap_or(json!("1970-01-01T00:00:00.000Z")),
            "time": total,
            "request": {
                "method": event.get("method").and_then(Value::as_str).unwrap_or("GET"),
                "url": diagnostic_url(event.get("url").and_then(Value::as_str).unwrap_or("")),
                "httpVersion": http_version,
                "headers": request_headers,
                "queryString": [],
                "cookies": [],
                "headersSize": -1,
                "bodySize": -1,
            },
            "response": {
                "status": event.get("status").and_then(Value::as_i64).unwrap_or(0),
                "statusText": event.get("status_text").and_then(Value::as_str).unwrap_or(""),
                "httpVersion": http_version,
                "headers": response_headers,
                "cookies": [],
                "content": {"size": content_size, "mimeType": mime_type},
                "redirectURL": if redirect.is_empty() { String::new() } else { diagnostic_url(redirect) },
                "headersSize": -1,
                "bodySize": body_size,
            },
            "cache": {},
            "timings": timings,
        }));
    }
    let document = json!({
        "log": {
            "version": "1.2",
            "creator": {"name": "ViperCapture", "version": "1"},
            "comment": format!("{DIAGNOSTIC_NETWORK_PRIVACY} {DIAGNOSTIC_HAR_COMPLETENESS}"),
            "entries": entries,
        }
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&document).unwrap_or_default()
    )
    .into_bytes()
}

pub fn warc_document(events: &[Value]) -> Vec<u8> {
    fn headers(record_type: &str, content_type: &str, length: usize) -> Vec<u8> {
        let date = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        format!(
            "WARC/1.1\r\nWARC-Type: {record_type}\r\nWARC-Date: {date}\r\nWARC-Record-ID: <urn:uuid:{}>\r\nContent-Type: {content_type}\r\nContent-Length: {length}\r\n\r\n",
            uuid::Uuid::new_v4()
        ).into_bytes()
    }
    let info = br#"{"software":"ViperCapture","privacy":"headers, bodies, credentials, and query strings omitted"}"#;
    let mut output = headers("warcinfo", "application/json", info.len());
    output.extend_from_slice(info);
    output.extend_from_slice(b"\r\n\r\n");
    for event in events {
        let url = event.get("url").and_then(Value::as_str).unwrap_or("");
        let payload = serde_json::to_vec(event).unwrap_or_default();
        let mut head = headers("metadata", "application/json", payload.len());
        head.truncate(head.len() - 2);
        output.append(&mut head);
        output.extend_from_slice(b"WARC-Target-URI: ");
        output.extend_from_slice(url.as_bytes());
        output.extend_from_slice(b"\r\n\r\n");
        output.extend_from_slice(&payload);
        output.extend_from_slice(b"\r\n\r\n");
    }
    output
}

pub fn redact_trace_archive(body: &[u8], max_bytes: usize) -> RenderResult<Vec<u8>> {
    const SENSITIVE: &[&str] = &[
        "authorization",
        "cookie",
        "cookies",
        "headers",
        "postdata",
        "requestbody",
        "responsebody",
        "storagestate",
        "value",
    ];
    fn redact(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut out = Map::new();
                for (key, item) in object {
                    let lowered = key.to_lowercase();
                    if SENSITIVE.contains(&lowered.as_str()) {
                        out.insert(key.clone(), json!("[redacted]"));
                    } else if matches!(lowered.as_str(), "url" | "documenturl" | "baseurl")
                        && item.is_string()
                    {
                        out.insert(
                            key.clone(),
                            json!(diagnostic_url(item.as_str().unwrap_or(""))),
                        );
                    } else {
                        out.insert(key.clone(), redact(item));
                    }
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
            other => other.clone(),
        }
    }
    let reader = Cursor::new(body);
    let mut archive = zip::ZipArchive::new(reader).map_err(|_| {
        RenderError::new(
            "trace_invalid",
            "The trace archive could not be read.",
            500,
            true,
        )
    })?;
    let mut retained: Vec<(String, Vec<u8>, u64)> = Vec::new();
    let mut total: u64 = 0;
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|e| RenderError::internal(e.to_string()))?;
        let name = file
            .name()
            .map_err(|e| RenderError::internal(e.to_string()))?
            .to_string();
        let lowered = name.to_lowercase();
        if lowered.ends_with(".network") || format!("/{lowered}").contains("/resources/") {
            continue;
        }
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut data)
            .map_err(|e| RenderError::internal(e.to_string()))?;
        total += data.len() as u64;
        retained.push((name, data, file.size()));
    }
    if total > max_bytes as u64 {
        return Err(RenderError::new(
            "output_too_large",
            "The redacted trace exceeds the output limit.",
            413,
            false,
        ));
    }
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for (name, data, _) in retained {
        if name.to_lowercase().ends_with(".trace") {
            let mut lines: Vec<Vec<u8>> = Vec::new();
            for line in data.split(|byte| *byte == b'\n') {
                if line.is_empty() {
                    continue;
                }
                if let Ok(value) = serde_json::from_slice::<Value>(line) {
                    lines.push(serde_json::to_vec(&redact(&value)).unwrap_or_default());
                }
            }
            let mut joined = lines.join(&b"\n"[..]);
            if !joined.is_empty() {
                joined.push(b'\n');
            }
            entries.push((name, joined));
        } else {
            entries.push((name, data));
        }
    }
    write_zip(&entries)
}

/// Assemble the diagnostic bundle zip around the primary artifact.
pub fn diagnostic_bundle(
    artifact_body: &[u8],
    artifact_filename: &str,
    artifact_media_type: &str,
    artifact_metadata: &Value,
    console_events: &[Value],
    network_events: &[Value],
    include_console: bool,
    include_network: bool,
    include_har: bool,
    include_warc: bool,
    trace_zip: Option<Vec<u8>>,
    output_limit: usize,
) -> RenderResult<Vec<u8>> {
    let mut metadata = artifact_metadata.clone();
    if let Some(final_url) = metadata
        .get("final_url")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        metadata["final_url"] = json!(diagnostic_url(&final_url));
    }
    let mut manifest = json!({
        "schema_version": 1,
        "artifact": {
            "filename": artifact_filename,
            "media_type": artifact_media_type,
            "bytes": artifact_body.len(),
            "metadata": metadata,
        },
        "privacy": DIAGNOSTIC_NETWORK_PRIVACY,
    });
    if include_har {
        manifest["har_completeness"] = json!(DIAGNOSTIC_HAR_COMPLETENESS);
    }
    let published = public_network_events(network_events);
    let mut entries: Vec<(String, Vec<u8>)> = vec![
        (artifact_filename.to_string(), artifact_body.to_vec()),
        (
            "manifest.json".to_string(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&manifest).unwrap_or_default()
            )
            .into_bytes(),
        ),
    ];
    if include_console {
        entries.push((
            "console.json".to_string(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&json!(console_events)).unwrap_or_default()
            )
            .into_bytes(),
        ));
    }
    if include_network {
        entries.push((
            "network.json".to_string(),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&json!(published)).unwrap_or_default()
            )
            .into_bytes(),
        ));
    }
    if include_har {
        entries.push(("network.har".to_string(), har_document(network_events)));
    }
    if include_warc {
        entries.push(("network.warc".to_string(), warc_document(&published)));
    }
    if let Some(trace) = trace_zip {
        entries.push(("trace.zip".to_string(), trace));
    }
    if entries.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() > output_limit {
        return Err(RenderError::new(
            "output_too_large",
            "The diagnostic bundle exceeds the output limit.",
            413,
            false,
        ));
    }
    let body = write_zip(&entries)?;
    if body.len() > output_limit {
        return Err(RenderError::new(
            "output_too_large",
            "The diagnostic bundle exceeds the output limit.",
            413,
            false,
        ));
    }
    Ok(body)
}

/// Python emits manifest entries in a stored zip for diff stability.
pub fn write_diagnostic_zip(entries: &[(String, Vec<u8>)]) -> RenderResult<Vec<u8>> {
    write_zip(entries)
}

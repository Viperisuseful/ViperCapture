//! Agent-friendly command-line client for the ViperCapture service.
//!
//! The saved file path is written to stdout. Errors are one JSON object on
//! stderr. Exit 0 is success, 2 is a bad command, and 1 is a capture or
//! network failure.

use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub const DEFAULT_SERVER: &str = "http://127.0.0.1:8787";

pub struct CliError {
    pub message: String,
    pub code: Option<String>,
    pub status: Option<u16>,
    pub exit_code: i32,
}
impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            status: None,
            exit_code: 1,
        }
    }
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            status: None,
            exit_code: 2,
        }
    }
    pub fn document(&self) -> Value {
        let mut doc = json!({"ok": false, "error": self.message});
        if let Some(code) = &self.code {
            doc["code"] = json!(code);
        }
        if let Some(status) = self.status {
            doc["status"] = json!(status);
        }
        doc
    }
}
pub type CliResult<T> = Result<T, CliError>;

pub fn emit_error(error: &CliError) -> i32 {
    eprintln!(
        "{}",
        serde_json::to_string(&error.document()).unwrap_or_default()
    );
    error.exit_code
}

pub fn api_key(explicit: Option<&str>) -> Option<String> {
    if let Some(key) = explicit {
        if !key.is_empty() {
            return Some(key.to_string());
        }
    }
    for variable in ["VIPERCAPTURE_API_KEY", "VIPERCAPTURE_ADMIN_TOKEN"] {
        if let Ok(value) = std::env::var(variable) {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

pub fn client() -> CliResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| CliError::new(format!("HTTP client could not be built: {e}")))
}

pub async fn request(
    client: &reqwest::Client,
    method: reqwest::Method,
    server: &str,
    path: &str,
    key: Option<&str>,
    body: Option<Value>,
) -> CliResult<reqwest::Response> {
    let url = format!("{}{}", server.trim_end_matches('/'), path);
    let mut builder = client.request(method, &url);
    if let Some(key) = key {
        builder = builder.bearer_auth(key);
    }
    if let Some(body) = body {
        builder = builder.json(&body);
    }
    let response = builder.send().await.map_err(|e| {
        if e.is_connect() {
            CliError::new(format!("The ViperCapture server at {server} is unreachable. Start it with `vipercapture serve`."))
        } else {
            CliError::new(format!("The request failed: {e}"))
        }
    })?;
    Ok(response)
}

pub async fn parse_error(response: reqwest::Response) -> CliError {
    let status = response.status().as_u16();
    let body = response.bytes().await.unwrap_or_default();
    let mut error = CliError::new(format!("The server returned HTTP {status}."));
    error.status = Some(status);
    if let Ok(document) = serde_json::from_slice::<Value>(&body) {
        if let Some(inner) = document.get("error") {
            if let Some(message) = inner.get("message").and_then(Value::as_str) {
                error.message = message.to_string();
            }
            if let Some(code) = inner.get("code").and_then(Value::as_str) {
                error.code = Some(code.to_string());
            }
        }
    }
    error
}

pub async fn json_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    server: &str,
    path: &str,
    key: Option<&str>,
    body: Option<Value>,
) -> CliResult<Value> {
    let response = request(client, method, server, path, key, body).await?;
    if !response.status().is_success() {
        return Err(parse_error(response).await);
    }
    response
        .json()
        .await
        .map_err(|e| CliError::new(format!("The server response was not valid JSON: {e}")))
}

fn normalize_url(text: &str) -> CliResult<String> {
    let mut value = text.trim().to_string();
    if value.is_empty() {
        return Err(CliError::usage("URL must start with http:// or https://."));
    }
    if !value.contains("://") {
        value = format!("https://{value}");
    }
    let parsed = url::Url::parse(&value)
        .map_err(|_| CliError::usage("URL must start with http:// or https://."))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(CliError::usage("URL must start with http:// or https://."));
    }
    Ok(value)
}

fn suffix_format(path: &str) -> Option<&'static str> {
    let ext = std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_lowercase();
    Some(match ext.as_str() {
        "png" => "png",
        "jpg" | "jpeg" => "jpeg",
        "webp" => "webp",
        "avif" => "avif",
        "pdf" => "pdf",
        "html" | "htm" => "html",
        "md" | "markdown" => "markdown",
        "json" => "metadata",
        "webm" => "webm",
        "mp4" => "mp4",
        "gif" => "gif",
        _ => return None,
    })
}

pub fn infer_format(path: Option<&str>, explicit: Option<&str>) -> String {
    if let Some(explicit) = explicit {
        return match explicit {
            "jpg" => "jpeg",
            "md" => "markdown",
            other => other,
        }
        .to_string();
    }
    if let Some(path) = path {
        if path != "-" {
            if let Some(found) = suffix_format(path) {
                return found.to_string();
            }
        }
    }
    "png".to_string()
}

fn extension_for(format: &str) -> &'static str {
    match format {
        "png" => ".png",
        "jpeg" => ".jpg",
        "webp" => ".webp",
        "avif" => ".avif",
        "pdf" => ".pdf",
        "html" => ".html",
        "markdown" => ".md",
        "metadata" => ".json",
        "webm" => ".webm",
        "mp4" => ".mp4",
        "gif" => ".gif",
        _ => ".bin",
    }
}

fn derive_output_path(url: Option<&str>, format: &str) -> PathBuf {
    let mut stem = "capture".to_string();
    if let Some(url) = url {
        if let Ok(parsed) = url::Url::parse(url) {
            if let Some(host) = parsed.host_str() {
                let cleaned: String = host
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                if !cleaned.is_empty() {
                    stem = cleaned;
                }
            }
        }
    }
    let timestamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    PathBuf::from(format!("{stem}-{timestamp}{}", extension_for(format)))
}

fn validate_output_name(path: &str) -> CliResult<()> {
    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if name.is_empty() {
        return Err(CliError::usage("Output filename may not be empty."));
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 32)
    {
        return Err(CliError::usage(
            "Output filename contains characters that are not portable.",
        ));
    }
    let stem = name.split('.').next().unwrap_or("").to_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.starts_with("COM")
            && stem.len() == 4
            && stem.chars().last().is_some_and(|c| c.is_ascii_digit()))
        || (stem.starts_with("LPT")
            && stem.len() == 4
            && stem.chars().last().is_some_and(|c| c.is_ascii_digit()))
    {
        return Err(CliError::usage(
            "Output filename uses a reserved device name.",
        ));
    }
    Ok(())
}

fn read_text_source(
    inline: &Option<String>,
    file: &Option<String>,
    label: &str,
) -> CliResult<Option<String>> {
    if let Some(value) = inline {
        return Ok(Some(value.clone()));
    }
    if let Some(path) = file {
        if path == "-" {
            let mut buffer = String::new();
            use std::io::Read;
            std::io::stdin().read_to_string(&mut buffer).map_err(|e| {
                CliError::usage(format!("{label} could not be read from stdin: {e}"))
            })?;
            return Ok(Some(buffer));
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| CliError::usage(format!("{label} file could not be read: {e}")))?;
        return Ok(Some(text));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
pub fn build_capture_payload(args: &CaptureArgs) -> CliResult<Value> {
    let html = read_text_source(&args.html, &args.html_file, "HTML")?;
    let markdown = read_text_source(&args.markdown, &args.markdown_file, "Markdown")?;
    let sources = [args.url.is_some(), html.is_some(), markdown.is_some()]
        .iter()
        .filter(|v| **v)
        .count();
    if sources != 1 {
        return Err(CliError::usage(
            "Specify exactly one of a URL, --html/--html-file, or --markdown/--markdown-file.",
        ));
    }
    let mut payload = Map::new();
    if let Some(url) = &args.url {
        payload.insert("url".into(), json!(normalize_url(url)?));
    }
    if let Some(html) = html {
        if html.len() > 5 * 1024 * 1024 {
            return Err(CliError::usage("HTML input may not exceed 5242880 bytes."));
        }
        payload.insert("html".into(), json!(html));
    }
    if let Some(markdown) = markdown {
        if markdown.len() > 5 * 1024 * 1024 {
            return Err(CliError::usage(
                "Markdown input may not exceed 5242880 bytes.",
            ));
        }
        payload.insert("markdown".into(), json!(markdown));
    }
    if let Some(base_url) = &args.base_url {
        payload.insert("base_url".into(), json!(normalize_url(base_url)?));
    }
    let format = infer_format(args.output.as_deref(), args.format.as_deref());
    payload.insert("output".into(), json!(format));
    if let Some(engine) = &args.engine {
        payload.insert("engine".into(), json!(engine));
    }
    if let Some(full_page) = args.full_page {
        payload.insert("full_page".into(), json!(full_page));
    }

    let mut viewport = Map::new();
    let mut has_viewport = false;
    if let Some(size) = &args.viewport {
        viewport.insert("width".into(), json!(size[0]));
        viewport.insert("height".into(), json!(size[1]));
        has_viewport = true;
    }
    if let Some(scale) = args.scale {
        viewport.insert("device_scale_factor".into(), json!(scale));
        has_viewport = true;
    }
    if has_viewport {
        payload.insert("viewport".into(), Value::Object(viewport));
    }
    if let Some(device) = &args.device {
        payload.insert("environment".into(), json!({"device": device}));
    }
    if let Some(selector) = &args.selector {
        payload.insert("selector".into(), json!(selector));
    }
    if let Some(clip) = &args.clip {
        payload.insert(
            "clip".into(),
            json!({"x": clip[0], "y": clip[1], "width": clip[2], "height": clip[3]}),
        );
    }
    if let Some(lazy) = &args.lazy_load {
        payload.insert("lazy_load".into(), json!(lazy));
    }
    if let Some(profile) = &args.capture_profile {
        payload.insert("profile".into(), json!(profile));
    }
    if let Some(cache_key) = &args.cache_key {
        payload.insert("cache_key".into(), json!(cache_key));
        payload.insert("cache".into(), json!(true));
    }
    if let Some(cache) = args.cache {
        payload.insert("cache".into(), json!(cache));
    }
    if let Some(profile_id) = &args.profile_id {
        payload.insert("profile_id".into(), json!(profile_id));
    }

    let mut wait_for = Map::new();
    let mut has_wait = false;
    if let Some(selector) = &args.wait_selector {
        wait_for.insert("selector".into(), json!(selector));
        has_wait = true;
    }
    if let Some(text) = &args.wait_text {
        wait_for.insert("text".into(), json!(text));
        has_wait = true;
    }
    if let Some(event) = &args.wait_event {
        wait_for.insert("event".into(), json!(event));
        has_wait = true;
    }
    if let Some(state) = &args.wait_state {
        wait_for.insert("selector_state".into(), json!(state));
        has_wait = true;
    }
    if let Some(delay) = args.delay_ms {
        wait_for.insert("delay_ms".into(), json!(delay));
        has_wait = true;
    }
    if let Some(timeout) = args.timeout_ms {
        wait_for.insert("timeout_ms".into(), json!(timeout));
        has_wait = true;
    }
    if args.wait_images == Some(true) {
        wait_for.insert("images".into(), json!(true));
        has_wait = true;
    }
    if has_wait {
        payload.insert("wait_for".into(), Value::Object(wait_for));
    }

    let mut environment = match payload.remove("environment") {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    if let Some(scheme) = &args.color_scheme {
        environment.insert("color_scheme".into(), json!(scheme));
    }
    if let Some(reduced) = &args.reduced_motion {
        environment.insert("reduced_motion".into(), json!(reduced));
    }
    if let Some(media) = &args.media {
        environment.insert("media".into(), json!(media));
    }
    if let Some(locale) = &args.locale {
        environment.insert("locale".into(), json!(locale));
    }
    if let Some(timezone) = &args.timezone {
        environment.insert("timezone".into(), json!(timezone));
    }
    if !environment.is_empty() {
        payload.insert("environment".into(), Value::Object(environment));
    }

    if let Some(css) = read_text_source(&args.css, &args.css_file, "CSS")? {
        payload.insert("custom_css".into(), json!(css));
    }

    let mut network = Map::new();
    if let Some(agent) = &args.user_agent {
        network.insert("user_agent".into(), json!(agent));
    }
    if args.javascript == Some(false) {
        network.insert("java_script_enabled".into(), json!(false));
    }
    if args.bypass_csp == Some(true) {
        network.insert("bypass_csp".into(), json!(true));
    }
    if args.ignore_https_errors == Some(true) {
        network.insert("ignore_https_errors".into(), json!(true));
    }
    if !args.block_url.is_empty() {
        network.insert("block_url_patterns".into(), json!(args.block_url));
    }
    if !args.block_resource.is_empty() {
        network.insert("block_resource_types".into(), json!(args.block_resource));
    }
    if let Some(proxy) = &args.proxy {
        let mut proxy_map = json!({"server": proxy});
        if let Some(username) = &args.proxy_username {
            proxy_map["username"] = json!(username);
        }
        if let Some(password) = &args.proxy_password {
            proxy_map["password"] = json!(password);
        }
        if let Some(bypass) = &args.proxy_bypass {
            proxy_map["bypass"] = json!(bypass);
        }
        network.insert("proxy".into(), proxy_map);
    }
    if !network.is_empty() {
        payload.insert("network".into(), Value::Object(network));
    }

    if !args.header.is_empty() {
        let mut headers = Map::new();
        for header in &args.header {
            let Some((name, value)) = header.split_once(':') else {
                return Err(CliError::usage("--header values use the form Name: value."));
            };
            let name = name.trim();
            if name.is_empty() || name.len() > 128 {
                return Err(CliError::usage("header names must be 1 through 128 bytes."));
            }
            headers.insert(name.to_string(), json!(value.trim()));
        }
        payload.insert("headers".into(), Value::Object(headers));
    }
    if !args.cookie.is_empty() {
        let mut cookies = Vec::new();
        for spec in &args.cookie {
            let mut parts = spec.split(';').map(str::trim);
            let first = parts.next().unwrap_or("");
            let Some((name, value)) = first.split_once('=') else {
                return Err(CliError::usage(
                    "--cookie values use the form name=value; domain=host.",
                ));
            };
            let mut cookie = json!({"name": name.trim(), "value": value.trim()});
            for part in parts {
                if let Some((key, val)) = part.split_once('=') {
                    match key.trim().to_lowercase().as_str() {
                        "domain" => cookie["domain"] = json!(val.trim()),
                        "path" => cookie["path"] = json!(val.trim()),
                        "samesite" => cookie["same_site"] = json!(val.trim()),
                        "expires" | "expiry" => {
                            if let Ok(v) = val.trim().parse::<f64>() {
                                cookie["expires"] = json!(v);
                            }
                        }
                        _ => {}
                    }
                } else {
                    match part.to_lowercase().as_str() {
                        "secure" => cookie["secure"] = json!(true),
                        "httponly" => cookie["http_only"] = json!(true),
                        _ => {}
                    }
                }
            }
            cookies.push(cookie);
        }
        let mut network = match payload.remove("network") {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        network.insert("cookies".into(), json!(cookies));
        payload.insert("network".into(), Value::Object(network));
    }

    let mut cleanup = Map::new();
    if let Some(consent) = &args.consent {
        cleanup.insert("consent_mode".into(), json!(consent));
    }
    if args.block_ads == Some(true) {
        cleanup.insert("block_ads".into(), json!(true));
    }
    if args.block_trackers == Some(true) {
        cleanup.insert("block_trackers".into(), json!(true));
    }
    if args.block_chats == Some(true) {
        cleanup.insert("block_chats".into(), json!(true));
    }
    if args.block_newsletters == Some(true) {
        cleanup.insert("block_newsletters".into(), json!(true));
    }
    if !cleanup.is_empty() {
        payload.insert("cleanup".into(), Value::Object(cleanup));
    }

    if args.stealth == Some(true) {
        payload.insert("stealth".into(), json!(true));
    }

    let mut image = Map::new();
    if let Some(quality) = args.quality {
        image.insert("quality".into(), json!(quality));
    }
    if let Some(width) = args.image_width {
        image.insert("width".into(), json!(width));
    }
    if args.transparent == Some(true) {
        image.insert("transparent_background".into(), json!(true));
    }
    if args.optimize_for_speed == Some(true) {
        image.insert("optimize_for_speed".into(), json!(true));
    }
    if !image.is_empty() {
        payload.insert("image".into(), Value::Object(image));
    }

    if !args.fail_on.is_empty() {
        payload.insert("fail_on_status".into(), json!(args.fail_on));
    }
    if args.diagnostics == Some(true) {
        payload.insert("diagnostics".into(), json!({"bundle": true}));
    }
    if !args.js.is_empty() || !args.click.is_empty() {
        let mut actions = Vec::new();
        for selector in &args.click {
            actions.push(json!({"type": "click", "selector": selector}));
        }
        for script in &args.js {
            actions.push(json!({"type": "javascript", "value": script}));
        }
        payload.insert("actions".into(), json!(actions));
    }
    if let Some(from_json) = &args.from_json {
        let base_text = if from_json == "-" {
            let mut buffer = String::new();
            use std::io::Read;
            std::io::stdin()
                .read_to_string(&mut buffer)
                .map_err(|e| CliError::usage(format!("--from-json could not be read: {e}")))?;
            buffer
        } else {
            std::fs::read_to_string(from_json)
                .map_err(|e| CliError::usage(format!("--from-json file could not be read: {e}")))?
        };
        let base: Value = serde_json::from_str(&base_text)
            .map_err(|e| CliError::usage(format!("--from-json is not valid JSON: {e}")))?;
        let mut merged = base
            .as_object()
            .cloned()
            .ok_or_else(|| CliError::usage("--from-json must contain a JSON object."))?;
        // CLI flags override file fields.
        for (key, value) in payload {
            merged.insert(key, value);
        }
        return Ok(Value::Object(merged));
    }
    Ok(Value::Object(payload))
}

#[derive(clap::Args, Debug, Clone, Default)]
pub struct CaptureArgs {
    /// URL to capture.
    pub url: Option<String>,
    #[arg(long)]
    pub html: Option<String>,
    #[arg(long)]
    pub html_file: Option<String>,
    #[arg(long)]
    pub markdown: Option<String>,
    #[arg(long)]
    pub markdown_file: Option<String>,
    #[arg(long)]
    pub base_url: Option<String>,
    #[arg(long)]
    pub from_json: Option<String>,
    #[arg(long)]
    pub preset: Option<String>,
    #[arg(long, short)]
    pub output: Option<String>,
    #[arg(long)]
    pub format: Option<String>,
    #[arg(long)]
    pub engine: Option<String>,
    #[arg(long, num_args = 2, value_names = &["WIDTH", "HEIGHT"])]
    pub viewport: Option<Vec<u32>>,
    #[arg(long)]
    pub scale: Option<f64>,
    #[arg(long)]
    pub device: Option<String>,
    #[arg(long)]
    pub full_page: Option<bool>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long, num_args = 4, value_names = &["X", "Y", "WIDTH", "HEIGHT"])]
    pub clip: Option<Vec<f64>>,
    #[arg(long)]
    pub lazy_load: Option<String>,
    #[arg(long = "profile")]
    pub capture_profile: Option<String>,
    #[arg(long)]
    pub cache: Option<bool>,
    #[arg(long)]
    pub cache_key: Option<String>,
    #[arg(long)]
    pub profile_id: Option<String>,
    #[arg(long = "wait")]
    pub wait_selector: Option<String>,
    #[arg(long)]
    pub wait_text: Option<String>,
    #[arg(long)]
    pub wait_event: Option<String>,
    #[arg(long)]
    pub wait_state: Option<String>,
    #[arg(long)]
    pub delay_ms: Option<u32>,
    #[arg(long)]
    pub timeout_ms: Option<u32>,
    #[arg(long)]
    pub wait_images: Option<bool>,
    #[arg(long)]
    pub color_scheme: Option<String>,
    #[arg(long)]
    pub reduced_motion: Option<String>,
    #[arg(long)]
    pub media: Option<String>,
    #[arg(long)]
    pub locale: Option<String>,
    #[arg(long)]
    pub timezone: Option<String>,
    #[arg(long)]
    pub css: Option<String>,
    #[arg(long)]
    pub css_file: Option<String>,
    #[arg(long)]
    pub user_agent: Option<String>,
    #[arg(long)]
    pub javascript: Option<bool>,
    #[arg(long)]
    pub bypass_csp: Option<bool>,
    #[arg(long)]
    pub ignore_https_errors: Option<bool>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub header: Vec<String>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub cookie: Vec<String>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub block_url: Vec<String>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub block_resource: Vec<String>,
    #[arg(long)]
    pub proxy: Option<String>,
    #[arg(long)]
    pub proxy_username: Option<String>,
    #[arg(long)]
    pub proxy_password: Option<String>,
    #[arg(long)]
    pub proxy_bypass: Option<String>,
    #[arg(long)]
    pub consent: Option<String>,
    #[arg(long)]
    pub block_ads: Option<bool>,
    #[arg(long)]
    pub block_trackers: Option<bool>,
    #[arg(long)]
    pub block_chats: Option<bool>,
    #[arg(long)]
    pub block_newsletters: Option<bool>,
    #[arg(long)]
    pub stealth: Option<bool>,
    #[arg(long)]
    pub quality: Option<u32>,
    #[arg(long)]
    pub image_width: Option<u32>,
    #[arg(long)]
    pub transparent: Option<bool>,
    #[arg(long)]
    pub optimize_for_speed: Option<bool>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub fail_on: Vec<u32>,
    #[arg(long)]
    pub diagnostics: Option<bool>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub click: Vec<String>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub js: Vec<String>,
    #[arg(long, default_value = DEFAULT_SERVER)]
    pub server: String,
    #[arg(long)]
    pub api_key: Option<String>,
}

pub async fn cmd_capture(args: CaptureArgs) -> CliResult<PathBuf> {
    let payload = build_capture_payload(&args)?;
    let format = payload
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or("png")
        .to_string();
    let output = match &args.output {
        Some(path) => {
            validate_output_name(path)?;
            PathBuf::from(path)
        }
        None => derive_output_path(args.url.as_deref(), &format),
    };
    let client = client()?;
    let key = api_key(args.api_key.as_deref());
    let response = request(
        &client,
        reqwest::Method::POST,
        &args.server,
        "/v1/render",
        key.as_deref(),
        Some(payload),
    )
    .await?;
    if !response.status().is_success() {
        return Err(parse_error(response).await);
    }
    let body = response
        .bytes()
        .await
        .map_err(|e| CliError::new(format!("The response body could not be read: {e}")))?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                CliError::new(format!("The output directory could not be created: {e}"))
            })?;
        }
    }
    std::fs::write(&output, &body)
        .map_err(|e| CliError::new(format!("The output file could not be written: {e}")))?;
    Ok(output)
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

pub async fn cmd_jobs(server: &str, key: Option<&str>, command: &JobsCommand) -> CliResult<()> {
    let client = client()?;
    match command {
        JobsCommand::List { limit } => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                &format!("/v1/jobs?limit={limit}"),
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
        JobsCommand::Status { job_id } => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                &format!("/v1/jobs/{job_id}"),
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
        JobsCommand::Logs {
            job_id,
            after,
            follow,
        } => {
            let mut cursor = *after;
            loop {
                let mut path = format!("/v1/jobs/{job_id}/logs");
                if let Some(value) = cursor {
                    path.push_str(&format!("?after={value}"));
                }
                let value =
                    json_request(&client, reqwest::Method::GET, server, &path, key, None).await?;
                print_json(&value);
                if !follow {
                    break;
                }
                let entry_count = value
                    .get("logs")
                    .and_then(Value::as_array)
                    .map(|v| v.len())
                    .unwrap_or(0);
                if let Some(next) = value.get("next_after").and_then(Value::as_u64) {
                    cursor = Some(next);
                }
                let terminal = matches!(
                    value.get("status").and_then(Value::as_str),
                    Some("succeeded") | Some("failed") | Some("expired") | Some("cancelled")
                );
                let webhook_pending = value
                    .get("webhook_pending")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if terminal && !webhook_pending && entry_count == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        JobsCommand::Cancel { job_id } => {
            let response = request(
                &client,
                reqwest::Method::DELETE,
                server,
                &format!("/v1/jobs/{job_id}"),
                key,
                None,
            )
            .await?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            println!("{job_id}");
        }
        JobsCommand::Download { job_id, output } => {
            let response = request(
                &client,
                reqwest::Method::GET,
                server,
                &format!("/v1/jobs/{job_id}/result"),
                key,
                None,
            )
            .await?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            let body = response
                .bytes()
                .await
                .map_err(|e| CliError::new(e.to_string()))?;
            let path = output.clone().unwrap_or_else(|| format!("{job_id}.bin"));
            std::fs::write(&path, &body)
                .map_err(|e| CliError::new(format!("The output file could not be written: {e}")))?;
            println!("{path}");
        }
    }
    Ok(())
}

pub async fn cmd_schedules(
    server: &str,
    key: Option<&str>,
    command: &SchedulesCommand,
) -> CliResult<()> {
    let client = client()?;
    match command {
        SchedulesCommand::Create {
            name,
            cron,
            timezone,
            render_json,
            disable,
        } => {
            let render_text = std::fs::read_to_string(render_json)
                .map_err(|e| CliError::usage(format!("render JSON file could not be read: {e}")))?;
            let render: Value = serde_json::from_str(&render_text)
                .map_err(|e| CliError::usage(format!("render JSON is invalid: {e}")))?;
            let body = json!({"name": name, "cron": cron, "timezone": timezone, "enabled": !disable, "render": render});
            let value = json_request(
                &client,
                reqwest::Method::POST,
                server,
                "/v1/schedules",
                key,
                Some(body),
            )
            .await?;
            print_json(&value);
        }
        SchedulesCommand::List { limit } => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                &format!("/v1/schedules?limit={limit}"),
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
        SchedulesCommand::Get { schedule_id } => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                &format!("/v1/schedules/{schedule_id}"),
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
        SchedulesCommand::Delete { schedule_id } => {
            let response = request(
                &client,
                reqwest::Method::DELETE,
                server,
                &format!("/v1/schedules/{schedule_id}"),
                key,
                None,
            )
            .await?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            println!("{schedule_id}");
        }
        SchedulesCommand::Update {
            schedule_id,
            name,
            cron,
            timezone,
            enable,
            disable,
        } => {
            let mut body = Map::new();
            if let Some(name) = name {
                body.insert("name".into(), json!(name));
            }
            if let Some(cron) = cron {
                body.insert("cron".into(), json!(cron));
            }
            if let Some(timezone) = timezone {
                body.insert("timezone".into(), json!(timezone));
            }
            if *enable {
                body.insert("enabled".into(), json!(true));
            }
            if *disable {
                body.insert("enabled".into(), json!(false));
            }
            let value = json_request(
                &client,
                reqwest::Method::PATCH,
                server,
                &format!("/v1/schedules/{schedule_id}"),
                key,
                Some(Value::Object(body)),
            )
            .await?;
            print_json(&value);
        }
    }
    Ok(())
}

pub async fn cmd_profiles(
    server: &str,
    key: Option<&str>,
    command: &ProfilesCommand,
) -> CliResult<()> {
    let client = client()?;
    match command {
        ProfilesCommand::Create { storage_state } => {
            let mut body = Map::new();
            if let Some(path) = storage_state {
                let text = std::fs::read_to_string(path).map_err(|e| {
                    CliError::usage(format!("storage state file could not be read: {e}"))
                })?;
                let state: Value = serde_json::from_str(&text)
                    .map_err(|e| CliError::usage(format!("storage state JSON is invalid: {e}")))?;
                body.insert("state".into(), state);
            }
            let value = json_request(
                &client,
                reqwest::Method::POST,
                server,
                "/v1/profiles",
                key,
                Some(Value::Object(body)),
            )
            .await?;
            print_json(&value);
        }
        ProfilesCommand::Import { file, format } => {
            let text = if file == "-" {
                let mut buffer = String::new();
                use std::io::Read;
                std::io::stdin().read_to_string(&mut buffer).map_err(|e| {
                    CliError::usage(format!("session input could not be read: {e}"))
                })?;
                buffer
            } else {
                std::fs::read_to_string(file)
                    .map_err(|e| CliError::usage(format!("session file could not be read: {e}")))?
            };
            let body = json!({"data": text, "format": format});
            let value = json_request(
                &client,
                reqwest::Method::POST,
                server,
                "/v1/profiles/import",
                key,
                Some(body),
            )
            .await?;
            print_json(&value);
        }
        ProfilesCommand::Delete { profile_id } => {
            let response = request(
                &client,
                reqwest::Method::DELETE,
                server,
                &format!("/v1/profiles/{profile_id}"),
                key,
                None,
            )
            .await?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            println!("{profile_id}");
        }
    }
    Ok(())
}

pub async fn cmd_baselines(
    server: &str,
    key: Option<&str>,
    command: &BaselinesCommand,
) -> CliResult<()> {
    let client = client()?;
    match command {
        BaselinesCommand::Save { name, image } => {
            let bytes = std::fs::read(image)
                .map_err(|e| CliError::usage(format!("image file could not be read: {e}")))?;
            let part = reqwest::multipart::Part::bytes(bytes).file_name(image.clone());
            let form = reqwest::multipart::Form::new().part("image", part);
            let url = format!("{}/v1/baselines/{name}", server.trim_end_matches('/'));
            let mut builder = client.put(&url).multipart(form);
            if let Some(key) = key {
                builder = builder.bearer_auth(key);
            }
            let response = builder
                .send()
                .await
                .map_err(|e| CliError::new(e.to_string()))?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            let value: Value = response
                .json()
                .await
                .map_err(|e| CliError::new(e.to_string()))?;
            print_json(&value);
        }
        BaselinesCommand::List => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                "/v1/baselines",
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
        BaselinesCommand::Delete { name } => {
            let response = request(
                &client,
                reqwest::Method::DELETE,
                server,
                &format!("/v1/baselines/{name}"),
                key,
                None,
            )
            .await?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            println!("{name}");
        }
        BaselinesCommand::Compare {
            name,
            current,
            pixel_threshold,
            max_difference_ratio,
            output,
        } => {
            let bytes = std::fs::read(current)
                .map_err(|e| CliError::usage(format!("current image could not be read: {e}")))?;
            let part = reqwest::multipart::Part::bytes(bytes).file_name(current.clone());
            let form = reqwest::multipart::Form::new()
                .part("current", part)
                .text("pixel_threshold", pixel_threshold.to_string())
                .text("max_difference_ratio", max_difference_ratio.to_string());
            let url = format!(
                "{}/v1/baselines/{name}/compare",
                server.trim_end_matches('/')
            );
            let mut builder = client.post(&url).multipart(form);
            if let Some(key) = key {
                builder = builder.bearer_auth(key);
            }
            let response = builder
                .send()
                .await
                .map_err(|e| CliError::new(e.to_string()))?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            let passed = response
                .headers()
                .get("x-vipercapture-diff-passed")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = response
                .bytes()
                .await
                .map_err(|e| CliError::new(e.to_string()))?;
            let path = output.clone().unwrap_or_else(|| format!("{name}-diff.zip"));
            std::fs::write(&path, &body)
                .map_err(|e| CliError::new(format!("The diff bundle could not be written: {e}")))?;
            println!("{path}");
            if passed == "false" {
                return Err(CliError::new("The visual comparison failed."));
            }
        }
    }
    Ok(())
}

pub async fn cmd_admin(server: &str, key: Option<&str>, command: &AdminCommand) -> CliResult<()> {
    let client = client()?;
    match command {
        AdminCommand::Projects {
            command: ProjectsCommand::List,
        } => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                "/v1/admin/projects",
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
        AdminCommand::Projects {
            command:
                ProjectsCommand::Create {
                    name,
                    requests_per_minute,
                    concurrency,
                },
        } => {
            let body = json!({"name": name, "requests_per_minute": requests_per_minute, "concurrency": concurrency});
            let value = json_request(
                &client,
                reqwest::Method::POST,
                server,
                "/v1/admin/projects",
                key,
                Some(body),
            )
            .await?;
            print_json(&value);
        }
        AdminCommand::Keys {
            command:
                KeysCommand::Create {
                    project_id,
                    name,
                    scopes,
                },
        } => {
            let scope_list: Vec<String> = scopes
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let body = json!({"name": name, "scopes": scope_list});
            let value = json_request(
                &client,
                reqwest::Method::POST,
                server,
                &format!("/v1/admin/projects/{project_id}/keys"),
                key,
                Some(body),
            )
            .await?;
            print_json(&value);
        }
        AdminCommand::Keys {
            command: KeysCommand::Revoke { key_id },
        } => {
            let response = request(
                &client,
                reqwest::Method::DELETE,
                server,
                &format!("/v1/admin/keys/{key_id}"),
                key,
                None,
            )
            .await?;
            if !response.status().is_success() {
                return Err(parse_error(response).await);
            }
            println!("{key_id}");
        }
        AdminCommand::Audit { limit } => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                &format!("/v1/admin/audit?limit={limit}"),
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
        AdminCommand::Status => {
            let value = json_request(
                &client,
                reqwest::Method::GET,
                server,
                "/v1/admin/status",
                key,
                None,
            )
            .await?;
            print_json(&value);
        }
    }
    Ok(())
}

fn presets_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".vipercapture")
        .join("presets.json")
}

fn load_presets() -> Map<String, Value> {
    std::fs::read_to_string(presets_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn save_presets(presets: &Map<String, Value>) -> CliResult<()> {
    let path = presets_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            CliError::new(format!("The preset directory could not be created: {e}"))
        })?;
    }
    let text = serde_json::to_string_pretty(&Value::Object(presets.clone())).unwrap_or_default();
    std::fs::write(&path, text)
        .map_err(|e| CliError::new(format!("Presets could not be written: {e}")))?;
    Ok(())
}

fn valid_preset_name(name: &str) -> CliResult<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(CliError::usage(
            "Preset names use letters, numbers, dot, dash, and underscore.",
        ));
    }
    Ok(())
}

pub async fn cmd_preset(command: &PresetCommand) -> CliResult<()> {
    match command {
        PresetCommand::List => {
            let presets = load_presets();
            let mut names: Vec<&String> = presets.keys().collect();
            names.sort();
            for name in names {
                println!("{name}");
            }
        }
        PresetCommand::Show { name } => {
            valid_preset_name(name)?;
            let presets = load_presets();
            let Some(value) = presets.get(name) else {
                return Err(CliError::new(format!("The preset {name:?} was not found.")));
            };
            print_json(value);
        }
        PresetCommand::Save { name, from_json } => {
            valid_preset_name(name)?;
            let text = std::fs::read_to_string(from_json)
                .map_err(|e| CliError::usage(format!("preset JSON file could not be read: {e}")))?;
            let value: Value = serde_json::from_str(&text)
                .map_err(|e| CliError::usage(format!("preset JSON is invalid: {e}")))?;
            if !value.is_object() {
                return Err(CliError::usage("The preset must be a JSON object."));
            }
            let mut presets = load_presets();
            presets.insert(name.clone(), value);
            save_presets(&presets)?;
            println!("{name}");
        }
        PresetCommand::Delete { name } => {
            valid_preset_name(name)?;
            let mut presets = load_presets();
            if presets.remove(name).is_none() {
                return Err(CliError::new(format!("The preset {name:?} was not found.")));
            }
            save_presets(&presets)?;
            println!("{name}");
        }
    }
    Ok(())
}

#[derive(clap::Subcommand, Debug)]
pub enum JobsCommand {
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    Status {
        job_id: String,
    },
    Logs {
        job_id: String,
        #[arg(long)]
        after: Option<u64>,
        #[arg(long)]
        follow: bool,
    },
    Cancel {
        job_id: String,
    },
    Download {
        job_id: String,
        #[arg(long, short)]
        output: Option<String>,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum SchedulesCommand {
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        cron: String,
        #[arg(long, default_value = "UTC")]
        timezone: String,
        #[arg(long)]
        render_json: String,
        #[arg(long)]
        disable: bool,
    },
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    Get {
        schedule_id: String,
    },
    Update {
        schedule_id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        cron: Option<String>,
        #[arg(long)]
        timezone: Option<String>,
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        disable: bool,
    },
    Delete {
        schedule_id: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum ProfilesCommand {
    Create {
        #[arg(long)]
        storage_state: Option<String>,
    },
    Import {
        #[arg(long)]
        file: String,
        #[arg(long, default_value = "auto")]
        format: String,
    },
    Delete {
        profile_id: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum BaselinesCommand {
    Save {
        name: String,
        #[arg(long)]
        image: String,
    },
    List,
    Delete {
        name: String,
    },
    Compare {
        name: String,
        #[arg(long)]
        current: String,
        #[arg(long, default_value_t = 0)]
        pixel_threshold: u8,
        #[arg(long, default_value_t = 0.0)]
        max_difference_ratio: f64,
        #[arg(long, short)]
        output: Option<String>,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum ProjectsCommand {
    List,
    Create {
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = 60)]
        requests_per_minute: i64,
        #[arg(long, default_value_t = 2)]
        concurrency: i64,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum KeysCommand {
    Create {
        #[arg(long)]
        project_id: String,
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "render,jobs,schedules,profiles,baselines")]
        scopes: String,
    },
    Revoke {
        key_id: String,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum AdminCommand {
    Projects {
        #[command(subcommand)]
        command: ProjectsCommand,
    },
    Keys {
        #[command(subcommand)]
        command: KeysCommand,
    },
    Audit {
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    Status,
}

#[derive(clap::Subcommand, Debug)]
pub enum PresetCommand {
    List,
    Show {
        name: String,
    },
    Save {
        name: String,
        #[arg(long)]
        from_json: String,
    },
    Delete {
        name: String,
    },
}

/// Gracefully stop the local API server using its shutdown token.
pub async fn cmd_kill(server: &str) -> Result<(), CliError> {
    let data_dir = std::env::var("VIPERCAPTURE_DATA_DIR").unwrap_or_else(|_| {
        directories::BaseDirs::new()
            .map(|d| {
                d.data_dir()
                    .join("vipercapture")
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_else(|| ".vipercapture".into())
    });
    let token_path = std::path::Path::new(&data_dir).join("shutdown-token");
    let token = std::fs::read_to_string(&token_path).map_err(|_| {
        CliError::new(format!(
            "No shutdown token found at {}. Is a local server running?",
            token_path.display()
        ))
    })?;
    let url = format!("{}/__vipercapture__/shutdown", server.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| CliError::new(e.to_string()))?;
    let response = client
        .post(&url)
        .header("x-vipercapture-shutdown-token", token.trim())
        .send()
        .await
        .map_err(|e| CliError::new(format!("The server at {server} is unreachable: {e}")))?;
    if response.status().is_success() {
        println!("{{\"ok\":true,\"stopping\":true}}");
        Ok(())
    } else {
        Err(CliError::new(format!(
            "The server refused the shutdown request (HTTP {}).",
            response.status()
        )))
    }
}

/// Open the desktop capture studio by launching the companion GUI binary.
pub fn cmd_gui() -> Result<(), CliError> {
    let binary = if cfg!(windows) {
        "vipercapture-gui.exe"
    } else {
        "vipercapture-gui"
    };
    let own_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()));
    let candidates: Vec<std::path::PathBuf> = [own_dir.map(|d| d.join(binary)), which_gui(binary)]
        .into_iter()
        .flatten()
        .collect();
    for candidate in &candidates {
        if candidate.is_file() {
            return std::process::Command::new(candidate)
                .spawn()
                .map(|_| ())
                .map_err(|e| {
                    CliError::new(format!("The capture studio could not be started: {e}"))
                });
        }
    }
    std::process::Command::new(binary)
        .spawn()
        .map(|_| ())
        .map_err(|_| CliError::new("The desktop capture studio (vipercapture-gui) is not installed. Build it with `cargo build --release -p vipercapture-gui`.".to_string()))
}

fn which_gui(binary: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

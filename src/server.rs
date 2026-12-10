use crate::contract::{BrowserEngine, OutputFormat, RenderRequest};
use crate::engine::{RenderEngine, RenderLimits};
use crate::error::{response_with_request_id, RenderError, RenderResult};
use crate::render_cache::RenderCache;
use crate::async_jobs::{public_job_document, public_job_log_entry, job_cursor, AsyncJobService, JobRecord, JobSettings};
use sha2::Digest;
use axum::{
    body::Bytes,
    extract::connect_info::ConnectInfo,
    extract::Multipart,
    extract::{DefaultBodyLimit, Query, State},
    http::{header, HeaderMap, HeaderValue, Request as AxumRequest, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use playwright_rs::api::LaunchOptions;
use playwright_rs::protocol::{Browser, BrowserType, Playwright};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{RwLock, Semaphore};
use tower_http::services::ServeDir;
use uuid::Uuid;

pub const APP_VERSION: &str = include_str!("../VERSION");
const OPENAPI_JSON: &[u8] = include_bytes!("../assets/openapi.json");
const CAPTURE_QUEUE_TIMEOUT_SECONDS: u64 = 30;

fn env_flag(name: &str, default: bool) -> bool {
    std::env::var(name).map(|v| v == "1").unwrap_or(default)
}
fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
fn env_string(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub hosted: bool,
    pub allow_scripts: bool,
    pub allow_custom_proxies: bool,
    pub max_concurrency: usize,
    pub browser_pool_size: usize,
    pub browser_recycle_renders: usize,
    pub process_role: String,
    pub cache_ttl_seconds: u64,
    pub cache_directory: PathBuf,
    pub cache_max_entries: usize,
    pub cache_max_bytes: usize,
    pub async_jobs_enabled: bool,
    pub async_workers: usize,
    pub async_queue_limit: usize,
    pub gpu_mode: String,
    pub gpu_backend: String,
    pub signing_secret: String,
    pub signing_admin_token: String,
    pub public_url: String,
    pub webhook_secret: String,
    pub allow_private_webhooks: bool,
    pub limits: RenderLimits,
}
impl ServerConfig {
    pub fn from_env(host: String, port: u16) -> Self {
        let hosted = env_flag("VIPERCAPTURE_HOSTED", false);
        let cpu = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(2);
        let max_concurrency = std::env::var("VIPERCAPTURE_MAX_CONCURRENCY").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| usize::max(2, usize::min(8, cpu)));
        let browser_pool_size = std::env::var("VIPERCAPTURE_BROWSER_POOL_SIZE").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| usize::max(1, usize::min(max_concurrency, max_concurrency.div_ceil(2))));
        let role = env_string("VIPERCAPTURE_ROLE", "all").to_ascii_lowercase();
        let async_jobs_enabled = std::env::var("VIPERCAPTURE_ASYNC_JOBS").map(|v| v != "0").unwrap_or(cfg!(unix));
        let gpu_mode = std::env::var("VIPERCAPTURE_GPU_MODE").unwrap_or_else(|_| if env_flag("VIPERCAPTURE_ENABLE_GPU", false) {"auto".into()} else {"off".into()}).to_ascii_lowercase();
        Self {
            host, port, hosted,
            allow_scripts: env_flag("VIPERCAPTURE_ALLOW_SCRIPTS", false),
            allow_custom_proxies: env_flag("VIPERCAPTURE_ALLOW_CUSTOM_PROXIES", !hosted),
            max_concurrency,
            browser_pool_size: usize::max(1, usize::min(max_concurrency, browser_pool_size)),
            browser_recycle_renders: env_usize("VIPERCAPTURE_BROWSER_RECYCLE_RENDERS", 1000),
            process_role: role.clone(),
            cache_ttl_seconds: env_usize("VIPERCAPTURE_CACHE_TTL_SECONDS", 86_400) as u64,
            cache_directory: std::env::var("VIPERCAPTURE_CACHE_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("VIPERCAPTURE_DATA_DIR").unwrap_or_else(|_| ".vipercapture".into())).join("cache")),
            cache_max_entries: env_usize("VIPERCAPTURE_CACHE_MAX_ENTRIES", 1000),
            cache_max_bytes: env_usize("VIPERCAPTURE_CACHE_MAX_BYTES", 512 * 1024 * 1024),
            async_jobs_enabled,
            async_workers: if role == "api" { 0 } else { max_concurrency },
            async_queue_limit: env_usize("VIPERCAPTURE_ASYNC_QUEUE_LIMIT", 1000),
            gpu_mode,
            gpu_backend: env_string("VIPERCAPTURE_GPU_BACKEND", "default").to_ascii_lowercase(),
            signing_secret: env_string("VIPERCAPTURE_SIGNING_SECRET", ""),
            signing_admin_token: env_string("VIPERCAPTURE_SIGNING_ADMIN_TOKEN", ""),
            public_url: env_string("VIPERCAPTURE_PUBLIC_URL", "").trim_end_matches('/').to_string(),
            webhook_secret: env_string("VIPERCAPTURE_WEBHOOK_SECRET", ""),
            allow_private_webhooks: env_flag("VIPERCAPTURE_ALLOW_PRIVATE_WEBHOOKS", false),
            limits: RenderLimits {
                output_bytes: env_usize("VIPERCAPTURE_MAX_OUTPUT_BYTES", 1024 * 1024 * 1024),
                max_pixels: env_usize("VIPERCAPTURE_MAX_PIXELS", 500_000_000) as u64,
                max_full_page_height: env_usize("VIPERCAPTURE_MAX_FULL_PAGE_HEIGHT", 100_000) as u32,
                max_viewport_width: env_usize("VIPERCAPTURE_MAX_WIDTH", 16_384) as u32,
                max_viewport_height: env_usize("VIPERCAPTURE_MAX_HEIGHT", 16_384) as u32,
                ..RenderLimits::default()
            },
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<ServerConfig>,
    pub engine: Arc<RenderEngine>,
    pub playwright: Arc<Playwright>,
    pub browsers: Arc<RwLock<HashMap<BrowserEngine, Vec<Browser>>>>,
    pub browser_cursor: Arc<AtomicUsize>,
    pub capture_slots: Arc<Semaphore>,
    pub diff_slots: Arc<Semaphore>,
    pub async_result_slots: Arc<Semaphore>,
    pub jobs: Arc<RwLock<Option<AsyncJobService>>>,
    pub render_cache: RenderCache,
    pub startup_error: Arc<RwLock<Option<String>>>,
    pub gpu_hardware_active: Arc<std::sync::atomic::AtomicBool>,
    pub gpu_mode: Arc<RwLock<String>>,
}

fn gpu_launch_args(mode: &str, backend: &str) -> Vec<String> {
    if mode == "off" { return Vec::new(); }
    let mut args = vec!["--enable-gpu".to_string()];
    if backend == "vulkan" && cfg!(target_os = "linux") { args.push("--use-angle=vulkan".into()); }
    args
}

fn browser_type(playwright: &Playwright, engine: BrowserEngine) -> BrowserType {
    match engine {
        BrowserEngine::Chromium => playwright.chromium().clone(),
        BrowserEngine::Firefox => playwright.firefox().clone(),
        BrowserEngine::Webkit => playwright.webkit().clone(),
    }
}

async fn launch_browser(playwright: &Playwright, config: &ServerConfig, engine: BrowserEngine) -> Result<Browser, playwright_rs::Error> {
    let browser_type = browser_type(playwright, engine);
    let mut options = LaunchOptions::new().headless(true);
    if engine == BrowserEngine::Chromium {
        options = options.channel("chromium".into()).args(gpu_launch_args(&config.gpu_mode, &config.gpu_backend));
        let mut env: HashMap<String,String> = std::env::vars().collect();
        env.insert("XDG_CACHE_HOME".into(), "/tmp/chromium-cache".into());
        env.insert("XDG_CONFIG_HOME".into(), "/tmp/chromium-config".into());
        options = options.env(env);
    }
    browser_type.launch_with_options(options).await
}

async fn hardware_gpu_active(browser: &Browser) -> bool {
    let Ok(session) = browser.new_browser_cdp_session().await else { return false; };
    let value = session.send("SystemInfo.getInfo", None).await.ok();
    session.detach().await.ok();
    let Some(value) = value else { return false; };
    let inner = value.get("result").unwrap_or(&value);
    let gpu = inner.get("gpu");
    let description = gpu.map(|v| v.to_string().to_ascii_lowercase()).unwrap_or_default();
    if description.contains("swiftshader") || description.contains("llvmpipe") || description.contains("software rasterizer") { return false; }
    gpu.and_then(|g| g.get("featureStatus")).and_then(|f| f.get("gpu_compositing")).and_then(Value::as_str).is_some_and(|v| v.starts_with("enabled"))
}

pub async fn create_state(config: ServerConfig) -> Result<AppState, Box<dyn std::error::Error + Send + Sync>> {
    let playwright = Playwright::launch().await?;
    let render_cache = RenderCache::start(
        &config.cache_directory,
        config.cache_ttl_seconds,
        config.cache_max_entries,
        config.cache_max_bytes,
        format!("hosted={};scripts={};max_pixels={}", usize::from(config.hosted), usize::from(config.allow_scripts), config.limits.max_pixels),
    )?;
    let state = AppState {
        capture_slots: Arc::new(Semaphore::new(config.max_concurrency)),
        diff_slots: Arc::new(Semaphore::new(env_usize("VIPERCAPTURE_DIFF_CONCURRENCY", 1))),
        async_result_slots: Arc::new(Semaphore::new(env_usize("VIPERCAPTURE_ASYNC_RESULT_CONCURRENCY", 2))),
        jobs: Arc::new(RwLock::new(None)),
        render_cache,
        engine: Arc::new(RenderEngine::new(crate::engine::EngineOptions {
            hosted: config.hosted,
            allow_scripts: config.allow_scripts,
            allow_proxies: Some(config.allow_custom_proxies),
            hardware_video: config.gpu_mode != "off",
        })),
        playwright: Arc::new(playwright),
        browsers: Arc::new(RwLock::new(HashMap::new())),
        browser_cursor: Arc::new(AtomicUsize::new(0)),
        startup_error: Arc::new(RwLock::new(None)),
        gpu_hardware_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        gpu_mode: Arc::new(RwLock::new(config.gpu_mode.clone())),
        config: Arc::new(config),
    };
    // Warm all engines exactly like the Python service. Chromium receives the
    // configured pool; Firefox and WebKit are lightweight single-browser pools.
    for engine in [BrowserEngine::Chromium, BrowserEngine::Firefox, BrowserEngine::Webkit] {
        let target = if engine == BrowserEngine::Chromium { state.config.browser_pool_size } else { 1 };
        let mut successes = Vec::new();
        let mut last_error = None;
        for _ in 0..target {
            match tokio::time::timeout(Duration::from_secs(20), launch_browser(state.playwright.as_ref(), &state.config, engine)).await {
                Ok(Ok(browser)) => successes.push(browser),
                Ok(Err(error)) => last_error = Some(error.to_string()),
                Err(_) => last_error = Some("browser launch timed out".into()),
            }
        }
        if successes.is_empty() {
            *state.startup_error.write().await = Some(format!("{} browser unavailable: {}", engine.as_str(), last_error.unwrap_or_else(|| "unknown".into())));
        }
        state.browsers.write().await.insert(engine, successes);
    }
    if state.config.gpu_mode != "off" {
        if let Some(browser) = state.browsers.read().await.get(&BrowserEngine::Chromium).and_then(|v| v.first()) {
            state.gpu_hardware_active.store(hardware_gpu_active(browser).await, Ordering::SeqCst);
        }
    }
    if state.config.async_jobs_enabled {
        let settings = JobSettings::from_env(state.config.async_workers, true);
        let service = AsyncJobService::create(settings).await?;
        let runtime = state.clone();
        service.clone().start_workers(state.config.async_workers, move |payload, job| {
            let runtime = runtime.clone();
            async move { render_job_payload(runtime, payload, job).await }
        }).await;
        if !state.config.webhook_secret.is_empty() {
            let webhook_service = service.clone();
            let secret = state.config.webhook_secret.clone();
            let public_url = state.config.public_url.clone();
            tokio::spawn(async move { webhook_service.deliver_webhooks(&secret,&public_url).await; });
        }
        *state.jobs.write().await = Some(service);
    }
    Ok(state)
}

impl AppState {
    pub async fn browser_for(&self, engine: BrowserEngine) -> Result<Browser, RenderError> {
        {
            let pools = self.browsers.read().await;
            if let Some(pool) = pools.get(&engine) {
                let connected: Vec<Browser> = pool.iter().filter(|browser| browser.is_connected()).cloned().collect();
                if !connected.is_empty() {
                    let index = self.browser_cursor.fetch_add(1, Ordering::Relaxed) % connected.len();
                    return Ok(connected[index].clone());
                }
            }
        }
        match tokio::time::timeout(Duration::from_secs(20), launch_browser(self.playwright.as_ref(), &self.config, engine)).await {
            Ok(Ok(browser)) => {
                self.browsers.write().await.entry(engine).or_default().push(browser.clone());
                Ok(browser)
            }
            Ok(Err(error)) => Err(RenderError::new("browser_unavailable", format!("The {} browser is not installed or could not start.", engine.as_str()), 503, false).details(json!({"reason":error.to_string()}))),
            Err(_) => Err(RenderError::new("browser_unavailable", format!("The {} browser is not installed or could not start.", engine.as_str()), 503, false)),
        }
    }
    async fn chromium_ready(&self) -> bool {
        self.browsers.read().await.get(&BrowserEngine::Chromium).is_some_and(|pool| pool.iter().any(|b| b.is_connected()))
    }
}

#[derive(Clone, Debug)]
pub struct RequestId(pub String);

fn valid_request_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.as_bytes()[0].is_ascii_alphanumeric() && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}
fn reserved_project_request_id(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("_project-") {
        rest.len() >= 25 && rest[..24].bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) && rest.as_bytes()[24] == b':'
    } else { false }
}

fn error_response(error: RenderError, request_id: &str) -> Response {
    response_with_request_id(&error, request_id)
}

async fn request_id_middleware(mut request: AxumRequest<axum::body::Body>, next: Next) -> Response {
    let supplied = request.headers().get("x-request-id").and_then(|v| v.to_str().ok()).unwrap_or("");
    let id = if supplied.is_empty() { format!("req_{}", Uuid::new_v4().simple()) } else { supplied.to_string() };
    if !valid_request_id(&id) {
        return error_response(RenderError::new("request_id_invalid", "X-Request-Id must start with an alphanumeric character and use only letters, numbers, dot, underscore, colon, or dash.", 422, false).details(json!({"field":"X-Request-Id","constraint":"pattern"})), "req_invalid");
    }
    if reserved_project_request_id(&id) {
        return error_response(RenderError::new("request_id_reserved", "The supplied request id uses a reserved internal namespace.", 422, false), "req_invalid");
    }
    request.extensions_mut().insert(RequestId(id.clone()));
    let mut response = next.run(request).await;
    if let Ok(value) = HeaderValue::from_str(&id) { response.headers_mut().insert("x-request-id", value); }
    response
}

fn render_error(error: RenderError, Extension(request_id): &Extension<RequestId>) -> Response {
    error_response(error, &request_id.0)
}

async fn health() -> Json<Value> { Json(json!({"ready":true})) }

async fn ready(State(state): State<AppState>) -> Response {
    let ready = state.chromium_ready().await;
    (if ready {StatusCode::OK} else {StatusCode::SERVICE_UNAVAILABLE}, Json(json!({"ready":ready,"role":state.config.process_role,"async_jobs":state.config.async_jobs_enabled}))).into_response()
}

async fn identity() -> Json<Value> {
    let install_id = sha2::Sha256::digest(env!("CARGO_MANIFEST_DIR").as_bytes());
    Json(json!({"service":"vipercapture","install_id":hex::encode(install_id),"pid":std::process::id()}))
}

async fn openapi() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], OPENAPI_JSON).into_response()
}

async fn index() -> Response {
    let built = PathBuf::from("static/app/index.html");
    let path = if built.exists() { built } else { PathBuf::from("templates/index.html") };
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], bytes).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "frontend not found").into_response(),
    }
}

fn mp4_available() -> bool {
    // Match the Python service conservatively: ffmpeg is considered usable when
    // it is executable and reports libx264. The full encoder probe is still used
    // before video encoding in the render path.
    let executable = std::env::var("VIPERCAPTURE_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());
    let output = std::process::Command::new(&executable).arg("-hide_banner").arg("-encoders").output();
    output.ok().is_some_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("libx264"))
}

async fn app_config(State(state): State<AppState>) -> Json<Value> {
    let mut outputs: Vec<&str> = ["png","jpeg","webp","avif","pdf","html","markdown","metadata","webm","mp4","gif"].into();
    if !mp4_available() { outputs.retain(|v| *v != "mp4"); }
    Json(json!({
        "version": APP_VERSION.trim(),
        "control_plane": false,
        "presets": !state.config.hosted,
        "max_screenshot_pixels": state.config.limits.max_pixels,
        "max_viewport_width": state.config.limits.max_viewport_width,
        "max_viewport_height": state.config.limits.max_viewport_height,
        "max_full_page_height": state.config.limits.max_full_page_height,
        "max_output_bytes": state.config.limits.output_bytes,
        "max_concurrency": state.config.max_concurrency,
        "browser_pool_size": state.config.browser_pool_size,
        "cache_ttl_seconds": state.config.cache_ttl_seconds,
        "browser_engines": ["chromium","firefox","webkit"],
        "output_formats": outputs,
        "custom_proxies": state.config.allow_custom_proxies,
        "captcha_handler": false,
        "async_jobs": {"enabled":state.config.async_jobs_enabled,"workers":state.config.async_workers,"queue_limit":state.config.async_queue_limit},
        "gpu": {"mode":state.gpu_mode.try_read().map(|v|v.clone()).unwrap_or_else(|_|state.config.gpu_mode.clone()),"hardware_active":state.gpu_hardware_active.load(Ordering::SeqCst),"mutable":!state.config.hosted},
    }))
}

async fn render_v1(State(state): State<AppState>, request_id: Extension<RequestId>, body: Bytes) -> Response {
    let payload = match RenderRequest::parse_json(&body) {
        Ok(payload) => payload,
        Err(error) => return render_error(RenderError::new("invalid_request", error.0, 422, false), &request_id),
    };
    render_payload_response(state, payload, &request_id).await
}

async fn render_payload_response(state: AppState, payload: RenderRequest, request_id: &Extension<RequestId>) -> Response {
    if payload.delivery.webhook_url.is_some() {
        return render_error(RenderError::new("delivery_requires_async_job", "Webhook delivery is accepted only by POST /v1/jobs.", 422, false), &request_id);
    }
    if payload.output == OutputFormat::Mp4 && !mp4_available() {
        return render_error(RenderError::new("video_encoder_unavailable", "MP4 encoding requires ffmpeg with libx264 support.", 503, true), &request_id);
    }
    let cache_namespace: Option<&str> = None;
    let mut artifact = if payload.cache { state.render_cache.get(&payload, cache_namespace).await } else { None };
    let mut cache_hit = artifact.is_some();
    let mut queue_ms = 0u64;
    let mut render_ms = 0u64;
    if artifact.is_none() {
        let queue_started = Instant::now();
        let permit = match tokio::time::timeout(Duration::from_secs(CAPTURE_QUEUE_TIMEOUT_SECONDS), state.capture_slots.clone().acquire_owned()).await {
            Ok(Ok(permit)) => permit,
            _ => return render_error(RenderError::new("capture_queue_busy", "The render queue is busy.", 503, true), &request_id),
        };
        queue_ms = queue_started.elapsed().as_millis() as u64;
        let browser = match state.browser_for(payload.engine).await {
            Ok(browser) => browser,
            Err(error) => { drop(permit); return render_error(error, &request_id); }
        };
        // Repeat the cache lookup after queueing. Concurrent identical renders may
        // have populated the entry while this request waited for a capture slot.
        if payload.cache {
            artifact = state.render_cache.get(&payload, cache_namespace).await;
            cache_hit = artifact.is_some();
        }
        if artifact.is_none() {
            let render_started = Instant::now();
            let result = state.engine.render(&browser, &payload, &state.config.limits).await;
            drop(permit);
            match result {
                Ok(rendered) => {
                    render_ms = render_started.elapsed().as_millis() as u64;
                    if payload.cache { state.render_cache.put(&payload, &rendered, cache_namespace).await; }
                    artifact = Some(rendered);
                }
                Err(mut error) => {
                    if !browser.is_connected() {
                        // Drop disconnected pool members. The next request lazily replaces them.
                        if let Some(pool) = state.browsers.write().await.get_mut(&payload.engine) {
                            pool.retain(|item| item.is_connected());
                        }
                    }
                    error.headers.push(("X-ViperCapture-Queue-Ms".into(), queue_ms.to_string()));
                    return render_error(error, &request_id);
                }
            }
        } else { drop(permit); }
    }
    let artifact = artifact.expect("artifact populated above");
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(&artifact.media_type).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&format!("attachment; filename=\"{}\"", artifact.filename)).unwrap_or(HeaderValue::from_static("attachment")));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    for (name, value) in [
        ("X-ViperCapture-Queue-Ms", queue_ms.to_string()),
        ("X-ViperCapture-Render-Ms", render_ms.to_string()),
        ("X-ViperCapture-Cache", if payload.cache { if cache_hit {"hit"} else {"miss"} } else {"disabled"}.to_string()),
        ("X-ViperCapture-Profile", payload.profile.as_str().to_string()),
    ] { headers.insert(header::HeaderName::from_bytes(name.as_bytes()).unwrap(), HeaderValue::from_str(&value).unwrap()); }
    for (key, header_name) in [
        ("width", "X-ViperCapture-Width"),
        ("height", "X-ViperCapture-Height"),
        ("navigation_status", "X-ViperCapture-Navigation-Status"),
        ("encode_ms", "X-ViperCapture-Encode-Ms"),
    ] {
        if let Some(value) = artifact.metadata.get(key).and_then(Value::as_f64) {
            headers.insert(header::HeaderName::from_bytes(header_name.as_bytes()).unwrap(), HeaderValue::from_str(&value.round().to_string()).unwrap());
        }
    }
    if !headers.contains_key("X-ViperCapture-Encode-Ms") {
        headers.insert(header::HeaderName::from_static("x-vipercapture-encode-ms"), HeaderValue::from_static("0"));
    }
    (StatusCode::OK, headers, artifact.body).into_response()
}

async fn screenshotone_compatible(State(state): State<AppState>, request_id: Extension<RequestId>, Query(query): Query<HashMap<String,String>>) -> Response {
    match crate::compatibility::screenshotone_request(&query) {
        Ok(payload) => render_payload_response(state,payload,&request_id).await,
        Err(message) => render_error(RenderError::new("compatibility_options_invalid",message,422,false),&request_id),
    }
}

async fn urlbox_compatible_sync(State(state): State<AppState>, request_id: Extension<RequestId>, body: Bytes) -> Response {
    let document: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return render_error(RenderError::new("compatibility_options_invalid",error.to_string(),422,false),&request_id),
    };
    match crate::compatibility::urlbox_request(document) {
        Ok(payload) => render_payload_response(state,payload,&request_id).await,
        Err(message) => render_error(RenderError::new("compatibility_options_invalid",message,422,false),&request_id),
    }
}

async fn render_job_payload(state: AppState, payload: RenderRequest, job: JobRecord) -> Result<(crate::engine::RenderArtifact,u64),RenderError> {
    let started=Instant::now();
    if payload.cache {
        if let Some(cached)=state.render_cache.get(&payload,None).await {
            if let Some(service)=state.jobs.read().await.clone() {
                service.record_log(&job.id,"info","render.cache_hit","Served from render cache.",job.attempt_count).await;
            }
            return Ok((cached,0));
        }
    }
    if !state.chromium_ready().await && payload.engine==BrowserEngine::Chromium {
        return Err(RenderError::new("browser_unavailable","The chromium browser is not installed or could not start.",503,true));
    }
    let permit=state.capture_slots.clone().acquire_owned().await.map_err(|_|RenderError::new("capture_queue_busy","The render queue is busy.",503,true))?;
    let browser=state.browser_for(payload.engine).await?;
    let render_started=Instant::now();
    let result=state.engine.render(&browser,&payload,&state.config.limits).await;
    drop(permit);
    match result{
        Ok(artifact)=>{
            let render_ms=render_started.elapsed().as_millis() as u64;
            if payload.cache{state.render_cache.put(&payload,&artifact,None).await;}
            let _=started;
            Ok((artifact,render_ms))
        }
        Err(error)=>Err(error),
    }
}

fn is_public_ip(ip:std::net::IpAddr)->bool{
    match ip{
        std::net::IpAddr::V4(v)=>{
            let o=v.octets();
            !(o[0]==0||o[0]==10||o[0]==127||(o[0]==169&&o[1]==254)||(o[0]==172&&(16..=31).contains(&o[1]))||(o[0]==192&&o[1]==168)||o[0]>=224||(o[0]==100&&(64..=127).contains(&o[1]))||(o[0]==192&&o[1]==0)||(o[0]==192&&o[1]==0&&o[2]==2)||(o[0]==198&&(18..=19).contains(&o[1]))||(o[0]==198&&o[1]==51&&o[2]==100)||(o[0]==203&&o[1]==0&&o[2]==113))
        }
        std::net::IpAddr::V6(v)=>{
            let s=v.segments();
            !(v.is_unspecified()||v.is_loopback()||v.is_multicast()||(s[0]&0xff00)==0xfe00||(s[0]&0xffc0)==0xfe80||s[0]==0x2001&&s[1]==0x0db8)
        }
    }
}

async fn validate_webhook_target(config:&ServerConfig,url:&url::Url)->RenderResult<()> {
    if !matches!(url.scheme(),"http"|"https") || url.host_str().is_none() {
        return Err(RenderError::new("webhook_url_invalid","The webhook URL must use HTTP or HTTPS.",422,false));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RenderError::new("webhook_url_invalid","Webhook URLs may not contain credentials.",422,false));
    }
    let host=url.host_str().unwrap_or_default().trim_end_matches('.');
    let port=url.port_or_known_default().unwrap_or(if url.scheme()=="https"{443}else{80});
    let addresses=tokio::time::timeout(Duration::from_secs(5),tokio::net::lookup_host((host,port))).await
        .map_err(|_|RenderError::new("webhook_url_not_public","The webhook hostname could not be resolved safely.",422,false))?
        .map_err(|_|RenderError::new("webhook_url_not_public","The webhook hostname could not be resolved safely.",422,false))?;
    let ips:Vec<std::net::IpAddr>=addresses.map(|addr|addr.ip()).collect();
    if ips.is_empty() || (!config.allow_private_webhooks && !ips.iter().all(|ip|is_public_ip(*ip))) {
        return Err(RenderError::new("webhook_url_not_public","Private and non-public webhook URLs are blocked.",422,false));
    }
    Ok(())
}
async fn validate_job_delivery(state:&AppState,payload:&RenderRequest)->RenderResult<()> {
    if let Some(url)=&payload.delivery.webhook_url {
        if state.config.webhook_secret.len()<32 {
            return Err(RenderError::new("webhooks_disabled","Webhook delivery is disabled for this ViperCapture instance.",503,false));
        }
        let parsed=url::Url::parse(url).map_err(|_|RenderError::new("webhook_url_invalid","The webhook URL must use HTTP or HTTPS.",422,false))?;
        validate_webhook_target(&state.config,&parsed).await?;
    }
    Ok(())
}
fn validate_idempotency_key(value:&str)->RenderResult<()> {
    let valid=!value.is_empty()&&value.len()<=128&&value.as_bytes()[0].is_ascii_alphanumeric()&&value.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'_'|b':'|b'-'));
    if valid{Ok(())}else{Err(RenderError::new("idempotency_key_invalid","Idempotency-Key must contain 1 to 128 safe characters.",422,false))}
}
async fn job_service(state:&AppState)->RenderResult<AsyncJobService>{
    state.jobs.read().await.clone().ok_or_else(||RenderError::new("async_jobs_disabled","Async jobs are disabled for this ViperCapture instance.",503,false))
}

async fn create_render_job(State(state): State<AppState>, request_id: Extension<RequestId>, headers: HeaderMap, body: Bytes) -> Response {
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    let payload=match RenderRequest::parse_json(&body){Ok(v)=>v,Err(e)=>return render_error(RenderError::new("invalid_request",e.0,422,false),&request_id)};
    if let Err(error)=validate_job_delivery(&state,&payload).await{return render_error(error,&request_id)}
    let idempotency_key=headers.get("idempotency-key").and_then(|v|v.to_str().ok());
    if let Some(key)=idempotency_key&&let Err(error)=validate_idempotency_key(key){return render_error(error,&request_id)}
    match service.submit(&payload,&request_id.0.0,idempotency_key,None).await{
        Ok(job)=>{
            let document=public_job_document(&job);
            let mut response=(StatusCode::ACCEPTED,Json(document)).into_response();
            response.headers_mut().insert(header::LOCATION,HeaderValue::from_str(&format!("/v1/jobs/{}",job.id)).unwrap());
            response.headers_mut().insert(header::RETRY_AFTER,HeaderValue::from_static("1"));
            response.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));
            response
        }
        Err(error)=>render_error(error,&request_id),
    }
}

fn bulk_error_result(index:usize,id:Option<&str>,error:&RenderError)->Value{
    json!({"index":index,"id":id,"status":error.status_code,"accepted":false,"job":null,"error":{"code":error.code,"message":error.message,"retryable":error.retryable,"details":error.details}})
}
fn parse_bulk_request(body:&[u8])->Result<Vec<(Option<String>,Option<String>,RenderRequest)>,RenderError>{
    let document:Value=serde_json::from_slice(body).map_err(|e|RenderError::new("invalid_request",e.to_string(),422,false))?;
    let object=document.as_object().ok_or_else(||RenderError::new("invalid_request","request body must be a JSON object",422,false))?;
    if object.keys().any(|key|key!="items"){return Err(RenderError::new("invalid_request","unsupported bulk request field",422,false));}
    let Some(items)=object.get("items").and_then(Value::as_array)else{return Err(RenderError::new("invalid_request","items must contain 1 through 100 entries",422,false))};
    if items.is_empty()||items.len()>100{return Err(RenderError::new("invalid_request","items must contain 1 through 100 entries",422,false));}
    let mut output=Vec::new();
    for item in items{
        let object=item.as_object().ok_or_else(||RenderError::new("invalid_request","bulk items must be objects",422,false))?;
        if object.keys().any(|key|!matches!(key.as_str(),"id"|"idempotency_key"|"render")){return Err(RenderError::new("invalid_request","unsupported bulk item field",422,false));}
        let id=object.get("id").and_then(Value::as_str).map(str::to_string);
        if id.as_ref().is_some_and(|v|v.is_empty()||v.len()>128){return Err(RenderError::new("invalid_request","bulk item ids must contain 1 to 128 characters",422,false));}
        let key=object.get("idempotency_key").and_then(Value::as_str).map(str::to_string);
        if let Some(key)=&key{validate_idempotency_key(key)?;}
        let render_value=object.get("render").cloned().ok_or_else(||RenderError::new("invalid_request","bulk items require render",422,false))?;
        let render=RenderRequest::validate_value(render_value).map_err(|e|RenderError::new("invalid_request",e.0,422,false))?;
        output.push((id,key,render));
    }
    Ok(output)
}
fn bulk_internal_key(kind:&str,key:&str,suffix:&str)->String{format!("@bulk-{kind}:{}:{key}{suffix}",key.len())}
fn canonical_bulk_payload(items:&[(Option<String>,Option<String>,RenderRequest)])->Vec<u8>{
    let values:Vec<Value>=items.iter().map(|(id,key,render)|json!({"id":id,"idempotency_key":key,"render":crate::contract::canonical_render_document(render,false)})).collect();
    crate::contract::canonical_json_string(&json!({"items":values})).into_bytes()
}

async fn create_bulk_render_jobs(State(state):State<AppState>,request_id:Extension<RequestId>,headers:HeaderMap,body:Bytes)->Response{
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    let items=match parse_bulk_request(&body){Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    let bulk_key=headers.get("idempotency-key").and_then(|v|v.to_str().ok());
    if let Some(key)=bulk_key{
        if let Err(error)=validate_idempotency_key(key){return render_error(error,&request_id)}
        if items.iter().any(|(_,item_key,_)|item_key.is_some()){
            return render_error(RenderError::new("idempotency_key_ambiguous","Use either the Idempotency-Key header or per-item idempotency keys, not both.",422,false),&request_id);
        }
    }
    let bulk_fingerprint=bulk_key.map(|_|service.cipher().fingerprint_bytes(&canonical_bulk_payload(&items)));
    if let (Some(key),Some(fingerprint))=(bulk_key,bulk_fingerprint.as_ref()){
        let envelope=bulk_internal_key("envelope",key,"");
        if let Err(error)=service.claim_bulk_idempotency(&envelope,fingerprint).await{return render_error(error,&request_id)}
    }
    let mut results=Vec::new();let mut failures=0usize;
    for (index,(id,item_key,payload)) in items.iter().enumerate(){
        let accepted=(async{
            validate_job_delivery(&state,payload).await?;
            let derived=if let Some(key)=bulk_key{bulk_internal_key("header-item",key,&format!(":{index}"))}else{item_key.as_ref().map(|v|format!("@bulk-item:{v}")).unwrap_or_default()};
            let idempotency=if derived.is_empty(){None}else{Some(derived.as_str())};
            service.submit(payload,&format!("{}-{}",request_id.0.0,index+1),idempotency,bulk_fingerprint.clone()).await
        }).await;
        match accepted{
            Ok(job)=>results.push(json!({"index":index,"id":id,"status":202,"accepted":true,"job":public_job_document(&job),"error":null})),
            Err(error)=>{failures+=1;results.push(bulk_error_result(index,id.as_deref(),&error));}
        }
    }
    let mut response=Json(json!({"count":results.len(),"accepted":results.len()-failures,"failed":failures,"results":results})).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));
    response
}

async fn urlbox_compatible_async(State(state):State<AppState>,request_id:Extension<RequestId>,body:Bytes)->Response{
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    let document:Value=match serde_json::from_slice(&body){Ok(value)=>value,Err(error)=>return render_error(RenderError::new("compatibility_options_invalid",error.to_string(),422,false),&request_id)};
    let payload=match crate::compatibility::urlbox_request(document){Ok(payload)=>payload,Err(message)=>return render_error(RenderError::new("compatibility_options_invalid",message,422,false),&request_id)};
    if let Err(error)=validate_job_delivery(&state,&payload).await{return render_error(error,&request_id)}
    match service.submit(&payload,&request_id.0.0,None,None).await{
        Ok(job)=>{
            let document=public_job_document(&job);
            let mut response=(StatusCode::ACCEPTED,Json(document)).into_response();
            response.headers_mut().insert(header::LOCATION,HeaderValue::from_str(&format!("/v1/jobs/{}",job.id)).unwrap());
            response.headers_mut().insert(header::RETRY_AFTER,HeaderValue::from_static("1"));
            response
        }
        Err(error)=>render_error(error,&request_id),
    }
}

fn valid_job_id(id:&str)->bool{uuid::Uuid::parse_str(id).is_ok()}
async fn read_render_job(State(state):State<AppState>,request_id:Extension<RequestId>,axum::extract::Path(job_id):axum::extract::Path<String>)->Response{
    if !valid_job_id(&job_id){return render_error(RenderError::new("invalid_request","job_id must be a valid UUID",422,false),&request_id)}
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    match service.get(&job_id).await{
        Ok(Some(job))=>{let mut r=Json(public_job_document(&job)).into_response();r.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));r}
        Ok(None)=>render_error(RenderError::new("job_not_found","The async job was not found.",404,false),&request_id),
        Err(error)=>render_error(error,&request_id),
    }
}
async fn cancel_render_job(State(state):State<AppState>,request_id:Extension<RequestId>,axum::extract::Path(job_id):axum::extract::Path<String>)->Response{
    if !valid_job_id(&job_id){return render_error(RenderError::new("invalid_request","job_id must be a valid UUID",422,false),&request_id)}
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    match service.cancel(&job_id).await{
        Ok(Some(job))=>{let mut r=Json(public_job_document(&job)).into_response();r.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));r}
        Ok(None)=>render_error(RenderError::new("job_not_found","The async job was not found.",404,false),&request_id),
        Err(error)=>render_error(error,&request_id),
    }
}
async fn list_render_jobs(State(state):State<AppState>,request_id:Extension<RequestId>,Query(query):Query<HashMap<String,String>>)->Response{
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    let limit=query.get("limit").and_then(|v|v.parse::<usize>().ok()).unwrap_or(50).clamp(1,100);
    let after=query.get("after").map(String::as_str);
    let status=query.get("status").map(String::as_str);
    match service.list(limit+1,after,status).await{
        Ok(mut records)=>{
            let has_more=records.len()>limit;records.truncate(limit);
            let next=if has_more{records.last().map(job_cursor)}else{None};
            let jobs:Vec<Value>=records.iter().map(public_job_document).collect();
            let mut r=Json(json!({"count":jobs.len(),"jobs":jobs,"next_cursor":next})).into_response();
            r.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));r
        }
        Err(error)=>render_error(error,&request_id),
    }
}
async fn read_render_job_logs(State(state):State<AppState>,request_id:Extension<RequestId>,axum::extract::Path(job_id):axum::extract::Path<String>,Query(query):Query<HashMap<String,String>>)->Response{
    if !valid_job_id(&job_id){return render_error(RenderError::new("invalid_request","job_id must be a valid UUID",422,false),&request_id)}
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    let job=match service.get(&job_id).await{Ok(Some(job))=>job,Ok(None)=>return render_error(RenderError::new("job_not_found","The async job was not found.",404,false),&request_id),Err(e)=>return render_error(e,&request_id)};
    let after=query.get("after").and_then(|v|v.parse::<i64>().ok());
    let limit=query.get("limit").and_then(|v|v.parse::<usize>().ok()).unwrap_or(200).clamp(1,500);
    match service.logs(&job_id,after,limit+1).await{
        Ok(mut entries)=>{
            let has_more=entries.len()>limit;entries.truncate(limit);
            let next_after=entries.last().map(|e|e.seq).or(after);
            let logs:Vec<Value>=entries.iter().map(public_job_log_entry).collect();
            let webhook_pending=job.webhook_payload.is_some()&&job.webhook_event_status.is_some();
            let mut r=Json(json!({"job_id":job.id,"status":job.status,"webhook_pending":webhook_pending,"count":logs.len(),"logs":logs,"next_after":next_after,"has_more":has_more})).into_response();
            r.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));r
        }
        Err(error)=>render_error(error,&request_id),
    }
}
async fn read_render_job_result(State(state):State<AppState>,request_id:Extension<RequestId>,axum::extract::Path(job_id):axum::extract::Path<String>)->Response{
    if !valid_job_id(&job_id){return render_error(RenderError::new("invalid_request","job_id must be a valid UUID",422,false),&request_id)}
    let service=match job_service(&state).await{Ok(v)=>v,Err(e)=>return render_error(e,&request_id)};
    let job=match service.get(&job_id).await{Ok(Some(job))=>job,Ok(None)=>return render_error(RenderError::new("job_not_found","The async job was not found.",404,false),&request_id),Err(e)=>return render_error(e,&request_id)};
    if job.status=="expired"&&job.error_code.as_deref()==Some("async_result_expired"){
        return render_error(RenderError::new("async_result_expired","The async job result is no longer available.",410,false),&request_id);
    }
    if job.status!="succeeded"{
        let retryable=matches!(job.status.as_str(),"queued"|"running");
        let mut error=RenderError::new("job_not_ready","The async job result is not available.",409,retryable).details(json!({"status":job.status}));
        if retryable{error=error.header("Retry-After","1");}
        return render_error(error,&request_id);
    }
    let permit=match state.async_result_slots.clone().acquire_owned().await{Ok(v)=>v,Err(_)=>return render_error(RenderError::new("job_not_ready","The async job result is not available.",409,true),&request_id)};
    let result=service.result(&job).await;
    drop(permit);
    let artifact=match result{Ok(Some(v))=>v,Ok(None)=>return render_error(RenderError::new("async_result_expired","The async job result is no longer available.",410,false),&request_id),Err(e)=>return render_error(e,&request_id)};
    let mut headers=HeaderMap::new();
    headers.insert(header::CONTENT_TYPE,HeaderValue::from_str(&artifact.1).unwrap_or(HeaderValue::from_static("application/octet-stream")));
    headers.insert(header::CONTENT_DISPOSITION,HeaderValue::from_str(&format!("attachment; filename=\"{}\"",artifact.2)).unwrap_or(HeaderValue::from_static("attachment")));
    headers.insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));
    (StatusCode::OK,headers,artifact.0).into_response()
}

async fn certified_capture_public_key(request_id:Extension<RequestId>)->Response{
    let secret=std::env::var("VIPERCAPTURE_CERTIFICATION_SECRET").unwrap_or_default();
    if secret.len()<32{return render_error(RenderError::new("certification_disabled","Certified captures are disabled.",503,false),&request_id);}
    Json(json!({"algorithm":"Ed25519","public_key":crate::render_cache::certification_public_key(&secret)})).into_response()
}

fn is_local_control_request(addr: &SocketAddr, headers: &HeaderMap) -> bool {
    let client = addr.ip().to_string();
    let host_header = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    let host = if host_header.starts_with('[') {
        host_header[1..host_header.find(']').unwrap_or(1)].to_string()
    } else { host_header.split(':').next().unwrap_or_default().to_string() };
    let port = host_header.rsplit_once(':').and_then(|(_,p)| p.parse::<u16>().ok()).unwrap_or(80);
    let expected = [format!("http://127.0.0.1:{port}"),format!("http://localhost:{port}"),format!("http://[::1]:{port}")];
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    matches!(client.as_str(),"127.0.0.1"|"::1") && matches!(host.as_str(),"127.0.0.1"|"localhost"|"::1") && origin.is_none_or(|origin| expected.iter().any(|v| v == origin))
}
fn local_detail(status: StatusCode, detail: &str) -> Response {
    (status,Json(json!({"detail":detail}))).into_response()
}

fn presets_file(config: &ServerConfig) -> PathBuf {
    config.cache_directory.parent().unwrap_or_else(|| std::path::Path::new(".vipercapture")).join("presets").join("presets.json")
}
fn read_presets(config: &ServerConfig) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(presets_file(config)) else { return Vec::new(); };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else { return Vec::new(); };
    items.into_iter().filter(|item| item.get("name").is_some_and(Value::is_string) && item.get("settings").is_some_and(Value::is_object)).collect()
}
fn write_presets(config: &ServerConfig, presets: &[Value]) -> Result<(),std::io::Error> {
    let path = presets_file(config);
    let directory = path.parent().expect("presets path has parent");
    std::fs::create_dir_all(directory)?;
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; let _=std::fs::set_permissions(directory,std::fs::Permissions::from_mode(0o700)); }
    let temporary = directory.join(format!(".presets.json.{}.tmp",std::process::id()));
    std::fs::write(&temporary,serde_json::to_string_pretty(presets).unwrap_or_default())?;
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; let _=std::fs::set_permissions(&temporary,std::fs::Permissions::from_mode(0o600)); }
    std::fs::rename(&temporary,path)
}

async fn list_local_presets(State(state): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Response {
    if !is_local_control_request(&addr,&headers) { return local_detail(StatusCode::FORBIDDEN,"Presets can only be managed from the local ViperCapture interface"); }
    let config = state.config.clone();
    let presets = tokio::task::spawn_blocking(move || read_presets(&config)).await.unwrap_or_default();
    Json(json!({"presets":presets})).into_response()
}
async fn save_local_preset(State(state): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    if !is_local_control_request(&addr,&headers) { return local_detail(StatusCode::FORBIDDEN,"Presets can only be managed from the local ViperCapture interface"); }
    let payload: Value = match serde_json::from_slice(&body) { Ok(v)=>v,Err(_)=>return local_detail(StatusCode::UNPROCESSABLE_ENTITY,"Preset payload must be a JSON object") };
    let name = payload.get("name").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    if name.is_empty() || name.chars().count() > 40 { return local_detail(StatusCode::UNPROCESSABLE_ENTITY,"Preset name must be 1-40 characters"); }
    let Some(settings) = payload.get("settings").filter(|value| value.is_object()).cloned() else { return local_detail(StatusCode::UNPROCESSABLE_ENTITY,"Preset settings must be a small JSON object"); };
    if serde_json::to_vec(&settings).map(|v|v.len()).unwrap_or(usize::MAX) > 131_072 { return local_detail(StatusCode::UNPROCESSABLE_ENTITY,"Preset settings must be a small JSON object"); }
    let config = state.config.clone();
    let result = tokio::task::spawn_blocking(move || {
        let mut presets = read_presets(&config);
        if presets.iter().any(|preset| preset.get("name").and_then(Value::as_str)==Some(name.as_str())) { return Err((StatusCode::CONFLICT,"A preset with that name already exists")); }
        if presets.len() >= 12 { return Err((StatusCode::UNPROCESSABLE_ENTITY,"Preset limit reached (12); delete one first")); }
        presets.insert(0,json!({"name":name,"settings":settings}));
        write_presets(&config,&presets).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR,"Preset storage failed"))?;
        Ok(presets)
    }).await.unwrap_or_else(|_| Err((StatusCode::INTERNAL_SERVER_ERROR,"Preset storage failed")));
    match result {
        Ok(presets) => (StatusCode::CREATED,Json(json!({"presets":presets}))).into_response(),
        Err((status,detail)) => local_detail(status,detail),
    }
}
async fn delete_local_preset(State(state): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    if !is_local_control_request(&addr,&headers) { return local_detail(StatusCode::FORBIDDEN,"Presets can only be managed from the local ViperCapture interface"); }
    let config = state.config.clone();
    let presets = tokio::task::spawn_blocking(move || {
        let presets: Vec<Value> = read_presets(&config).into_iter().filter(|preset| preset.get("name").and_then(Value::as_str)!=Some(name.as_str())).collect();
        let _ = write_presets(&config,&presets);
        presets
    }).await.unwrap_or_default();
    Json(json!({"presets":presets})).into_response()
}

async fn set_local_gpu_mode(State(state): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Response {
    if !is_local_control_request(&addr,&headers) { return local_detail(StatusCode::FORBIDDEN,"GPU mode can only be changed from the local ViperCapture interface"); }
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mode = payload.get("mode").and_then(Value::as_str).unwrap_or_default();
    if !matches!(mode,"off"|"auto") { return local_detail(StatusCode::UNPROCESSABLE_ENTITY,"GPU mode must be off or auto"); }
    if state.gpu_mode.read().await.as_str() == mode {
        return Json(json!({"gpu":{"mode":mode,"hardware_active":state.gpu_hardware_active.load(Ordering::SeqCst),"mutable":true}})).into_response();
    }
    if !state.chromium_ready().await {
        return render_error(RenderError::new("browser_unavailable","The chromium browser is not installed or could not start.",503,false),&Extension(RequestId("req_local".into())));
    }
    let mut replacement_config = (*state.config).clone();
    replacement_config.gpu_mode = mode.to_string();
    let target = state.config.browser_pool_size.max(1);
    let mut replacements = Vec::new();
    for _ in 0..target {
        match tokio::time::timeout(Duration::from_secs(15),launch_browser(state.playwright.as_ref(),&replacement_config,BrowserEngine::Chromium)).await {
            Ok(Ok(browser)) => replacements.push(browser),
            _ => {
                for browser in replacements { browser.close().await.ok(); }
                return render_error(RenderError::new("browser_unavailable","The chromium browser is not installed or could not start.",503,false),&Extension(RequestId("req_local".into())));
            }
        }
    }
    let hardware = hardware_gpu_active(&replacements[0]).await;
    let previous = {
        let mut pools = state.browsers.write().await;
        pools.insert(BrowserEngine::Chromium,replacements).unwrap_or_default()
    };
    *state.gpu_mode.write().await = mode.to_string();
    state.gpu_hardware_active.store(hardware,Ordering::SeqCst);
    tokio::spawn(async move { for browser in previous { browser.close().await.ok(); } });
    Json(json!({"gpu":{"mode":mode,"hardware_active":hardware,"mutable":true}})).into_response()
}

async fn create_signed_url(State(state): State<AppState>, request_id: Extension<RequestId>, headers: HeaderMap, Query(query): Query<HashMap<String,String>>, body: Bytes) -> Response {
    if state.config.signing_secret.is_empty() {
        return render_error(RenderError::new("signed_urls_disabled", "Signed render URLs are disabled for this ViperCapture instance.", 503, false), &request_id);
    }
    let expected = if state.config.signing_admin_token.is_empty() { &state.config.signing_secret } else { &state.config.signing_admin_token };
    let supplied = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let token = supplied.strip_prefix("Bearer ").unwrap_or_default();
    if token.len() != expected.len() || !constant_time_eq(token.as_bytes(),expected.as_bytes()) {
        return render_error(RenderError::new("signing_unauthorized", "A valid signing administrator token is required.", 401, false), &request_id);
    }
    let payload = match RenderRequest::parse_json(&body) {
        Ok(payload) => payload,
        Err(error) => return render_error(RenderError::new("invalid_request", error.0, 422, false), &request_id),
    };
    if payload.delivery.webhook_url.is_some() {
        return render_error(RenderError::new("delivery_requires_async_job", "Webhook delivery is accepted only by POST /v1/jobs.", 422, false), &request_id);
    }
    if payload.profile_id.is_some() {
        return render_error(RenderError::new("signed_profile_unsupported", "Signed render URLs cannot use persistent browser profiles.", 422, false), &request_id);
    }
    let ttl = query.get("ttl_seconds").map(|v| v.parse::<u64>()).transpose().ok().flatten().unwrap_or(3600);
    let (encoded,expires,signature) = match crate::signed_urls::sign_render_request(&payload,&state.config.signing_secret,ttl,None) {
        Ok(value) => value,
        Err(message) => return render_error(RenderError::new("signed_url_invalid",message,422,false),&request_id),
    };
    let path = format!("/v1/render/signed?payload={}&expires={}&signature={}", urlencoding(&encoded), expires, signature);
    let url = if state.config.public_url.is_empty() { path } else { format!("{}{}",state.config.public_url,path) };
    let mut response = (StatusCode::OK,Json(json!({"url":url,"expires":expires}))).into_response();
    response.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));
    response
}

async fn render_signed(State(state): State<AppState>, request_id: Extension<RequestId>, Query(query): Query<HashMap<String,String>>) -> Response {
    if state.config.signing_secret.is_empty() {
        return render_error(RenderError::new("signed_urls_disabled", "Signed render URLs are disabled for this ViperCapture instance.", 503, false), &request_id);
    }
    let (Some(payload),Some(expires_text),Some(signature)) = (query.get("payload"),query.get("expires"),query.get("signature")) else {
        return render_error(RenderError::new("signed_url_invalid", "The signed render payload is invalid.", 400, false), &request_id);
    };
    let Ok(expires) = expires_text.parse::<u64>() else {
        return render_error(RenderError::new("signed_url_invalid", "The signed render payload is invalid.", 400, false), &request_id);
    };
    let payload = match crate::signed_urls::verify_render_request(payload,expires,signature,&state.config.signing_secret,None) {
        Ok(payload) => payload,
        Err(error) => return render_error(error,&request_id),
    };
    if payload.profile_id.is_some() {
        return render_error(RenderError::new("signed_profile_unsupported", "Signed render URLs cannot use persistent browser profiles.", 422, false), &request_id);
    }
    let output = payload.output;
    let mut response = render_payload_response(state,payload,&request_id).await;
    if output != OutputFormat::Html {
        if let Some(value) = response.headers().get(header::CONTENT_DISPOSITION).and_then(|v|v.to_str().ok()).map(|v|v.replacen("attachment","inline",1)).and_then(|v|HeaderValue::from_str(&v).ok()) {
            response.headers_mut().insert(header::CONTENT_DISPOSITION,value);
        }
    }
    response.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("private, no-store"));
    response
}

fn constant_time_eq(a:&[u8],b:&[u8])->bool{ if a.len()!=b.len(){return false} let mut diff=0u8;for(x,y)in a.iter().zip(b){diff|=x^y} diff==0 }
fn urlencoding(value:&str)->String{ percent_encoding::percent_encode(value.as_bytes(),percent_encoding::NON_ALPHANUMERIC).to_string() }

async fn visual_diff_endpoint(State(state): State<AppState>, request_id: Extension<RequestId>, mut multipart: Multipart) -> Response {
    let permit = match tokio::time::timeout(Duration::from_secs(CAPTURE_QUEUE_TIMEOUT_SECONDS), state.diff_slots.clone().acquire_owned()).await {
        Ok(Ok(permit)) => permit,
        _ => return render_error(RenderError::new("diff_queue_busy", "The visual diff queue is busy.", 503, true), &request_id),
    };
    let mut baseline: Option<Bytes> = None;
    let mut current: Option<Bytes> = None;
    let mut pixel_threshold = 0u8;
    let mut max_difference_ratio = 0.0f64;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => { drop(permit); return render_error(RenderError::new("diff_options_invalid", format!("Multipart input is invalid: {error}"), 422, false), &request_id); }
        };
        let name = field.name().unwrap_or_default().to_string();
        let bytes = match field.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => { drop(permit); return render_error(RenderError::new("diff_options_invalid", format!("Multipart input is invalid: {error}"), 422, false), &request_id); }
        };
        match name.as_str() {
            "baseline" => baseline = Some(bytes),
            "current" => current = Some(bytes),
            "pixel_threshold" => {
                let Ok(text) = std::str::from_utf8(&bytes) else { drop(permit); return render_error(RenderError::new("diff_options_invalid", "pixel_threshold must be between 0 and 255", 422, false), &request_id); };
                let Ok(value) = text.parse::<u8>() else { drop(permit); return render_error(RenderError::new("diff_options_invalid", "pixel_threshold must be between 0 and 255", 422, false), &request_id); };
                pixel_threshold = value;
            }
            "max_difference_ratio" => {
                let Ok(text) = std::str::from_utf8(&bytes) else { drop(permit); return render_error(RenderError::new("diff_options_invalid", "max_difference_ratio must be between 0 and 1", 422, false), &request_id); };
                let Ok(value) = text.parse::<f64>() else { drop(permit); return render_error(RenderError::new("diff_options_invalid", "max_difference_ratio must be between 0 and 1", 422, false), &request_id); };
                max_difference_ratio = value;
            }
            _ => {}
        }
    }
    let (Some(baseline), Some(current)) = (baseline,current) else {
        drop(permit);
        return render_error(RenderError::new("diff_options_invalid", "baseline and current image files are required", 422, false), &request_id);
    };
    let result = tokio::task::spawn_blocking(move || crate::visual_diff::compare_images(&baseline,&current,pixel_threshold,max_difference_ratio).and_then(|result| crate::visual_diff::create_diff_bundle(&result).map(|bundle| (result,bundle)))).await;
    drop(permit);
    let (result,bundle) = match result {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => return render_error(error, &request_id),
        Err(error) => return render_error(RenderError::internal(format!("visual diff worker failed: {error}")), &request_id),
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    headers.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment; filename=\"visual-diff.zip\""));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert("X-ViperCapture-Diff-Passed", HeaderValue::from_str(if result.passed {"true"} else {"false"}).unwrap());
    headers.insert("X-ViperCapture-Difference-Ratio", HeaderValue::from_str(&format!("{:.8}",result.ratio)).unwrap());
    (StatusCode::OK,headers,bundle).into_response()
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/__vipercapture__/identity", get(identity))
        .route("/openapi.json", get(openapi))
        .route("/app-config", get(app_config))
        .route("/v1/render", post(render_v1))
        .route("/v1/diff", post(visual_diff_endpoint))
        .route("/take", get(screenshotone_compatible))
        .route("/compat/urlbox/v1/render/sync", post(urlbox_compatible_sync))
        .route("/v1/signed-url", post(create_signed_url))
        .route("/v1/render/signed", get(render_signed))
        .route("/v1/jobs", post(create_render_job).get(list_render_jobs))
        .route("/v1/jobs/bulk", post(create_bulk_render_jobs))
        .route("/v1/certification/public-key", get(certified_capture_public_key))
        .route("/compat/urlbox/v1/render/async", post(urlbox_compatible_async))
        .route("/v1/jobs/{job_id}", get(read_render_job).delete(cancel_render_job))
        .route("/v1/jobs/{job_id}/logs", get(read_render_job_logs))
        .route("/v1/jobs/{job_id}/result", get(read_render_job_result))
        .route("/local/presets", get(list_local_presets).post(save_local_preset))
        .route("/local/presets/{*name}", delete(delete_local_preset))
        .route("/local/gpu-mode", post(set_local_gpu_mode))
        .route("/", get(index))
        .nest_service("/static", ServeDir::new("static"))
        .layer(DefaultBodyLimit::max(state.config.limits.output_bytes.max(16 * 1024 * 1024)))
        .layer(middleware::from_fn(request_id_middleware))
        .with_state(state)
}

pub async fn serve(config: ServerConfig) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let bind = format!("{}:{}", config.host, config.port);
    let state = create_state(config).await?;
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("ViperCapture listening on http://{bind}");
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    }).await?;
    Ok(())
}

pub async fn serve_on(addr: SocketAddr, config: ServerConfig) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = config;
    config.host = addr.ip().to_string();
    config.port = addr.port();
    serve(config).await
}

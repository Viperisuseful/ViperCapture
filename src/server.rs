use crate::async_jobs::{
    AsyncJobService, JobRecord, JobSettings, job_cursor, public_job_document, public_job_log_entry,
};
use crate::contract::{BrowserEngine, OutputFormat, RenderRequest};
use crate::control_plane::{ControlPlane, Metrics, validate_control_configuration};
use crate::engine::{RenderEngine, RenderLimits};
use crate::error::{RenderError, RenderResult, response_with_request_id};
use crate::render_cache::RenderCache;
use crate::schedules::{ScheduleService, public_schedule_document, schedule_cursor};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::Multipart,
    extract::connect_info::ConnectInfo,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, HeaderValue, Request as AxumRequest, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use playwright_rs::api::LaunchOptions;
use playwright_rs::protocol::{Browser, BrowserType, Playwright, StorageState};
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{RwLock, Semaphore};
use uuid::Uuid;

pub const APP_VERSION: &str = include_str!("../VERSION");
const OPENAPI_JSON: &[u8] = include_bytes!("../assets/openapi.json");
const CAPTURE_QUEUE_TIMEOUT_SECONDS: u64 = 30;

fn env_flag(name: &str, default: bool) -> bool {
    std::env::var(name).map(|v| v == "1").unwrap_or(default)
}
fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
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
    pub control_enabled: bool,
    pub control_admin_token: String,
    pub control_secret: String,
    pub control_database: PathBuf,
    pub allow_query_auth: bool,
    pub metrics_public: bool,
    pub schedules_enabled: bool,
    pub limits: RenderLimits,
}
impl ServerConfig {
    pub fn from_env(host: String, port: u16) -> Self {
        let hosted = env_flag("VIPERCAPTURE_HOSTED", false);
        let cpu = std::thread::available_parallelism()
            .map(|v| v.get())
            .unwrap_or(2);
        let max_concurrency = std::env::var("VIPERCAPTURE_MAX_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| usize::max(2, usize::min(8, cpu)));
        let browser_pool_size = std::env::var("VIPERCAPTURE_BROWSER_POOL_SIZE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| {
                usize::max(1, usize::min(max_concurrency, max_concurrency.div_ceil(2)))
            });
        let role = env_string("VIPERCAPTURE_ROLE", "all").to_ascii_lowercase();
        let async_jobs_enabled = std::env::var("VIPERCAPTURE_ASYNC_JOBS")
            .map(|v| v != "0")
            .unwrap_or(cfg!(unix));
        let gpu_mode = std::env::var("VIPERCAPTURE_GPU_MODE")
            .unwrap_or_else(|_| {
                if env_flag("VIPERCAPTURE_ENABLE_GPU", false) {
                    "auto".into()
                } else {
                    "off".into()
                }
            })
            .to_ascii_lowercase();
        Self {
            host,
            port,
            hosted,
            allow_scripts: env_flag("VIPERCAPTURE_ALLOW_SCRIPTS", false),
            allow_custom_proxies: env_flag("VIPERCAPTURE_ALLOW_CUSTOM_PROXIES", !hosted),
            max_concurrency,
            browser_pool_size: usize::max(1, usize::min(max_concurrency, browser_pool_size)),
            browser_recycle_renders: env_usize("VIPERCAPTURE_BROWSER_RECYCLE_RENDERS", 1000),
            process_role: role.clone(),
            cache_ttl_seconds: env_usize("VIPERCAPTURE_CACHE_TTL_SECONDS", 86_400) as u64,
            cache_directory: std::env::var("VIPERCAPTURE_CACHE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    PathBuf::from(
                        std::env::var("VIPERCAPTURE_DATA_DIR")
                            .unwrap_or_else(|_| ".vipercapture".into()),
                    )
                    .join("cache")
                }),
            cache_max_entries: env_usize("VIPERCAPTURE_CACHE_MAX_ENTRIES", 1000),
            cache_max_bytes: env_usize("VIPERCAPTURE_CACHE_MAX_BYTES", 512 * 1024 * 1024),
            async_jobs_enabled,
            async_workers: if role == "api" { 0 } else { max_concurrency },
            async_queue_limit: env_usize("VIPERCAPTURE_ASYNC_QUEUE_LIMIT", 1000),
            gpu_mode,
            gpu_backend: env_string("VIPERCAPTURE_GPU_BACKEND", "default").to_ascii_lowercase(),
            signing_secret: env_string("VIPERCAPTURE_SIGNING_SECRET", ""),
            signing_admin_token: env_string("VIPERCAPTURE_SIGNING_ADMIN_TOKEN", ""),
            public_url: env_string("VIPERCAPTURE_PUBLIC_URL", "")
                .trim_end_matches('/')
                .to_string(),
            webhook_secret: env_string("VIPERCAPTURE_WEBHOOK_SECRET", ""),
            allow_private_webhooks: env_flag("VIPERCAPTURE_ALLOW_PRIVATE_WEBHOOKS", false),
            control_enabled: false,
            control_admin_token: String::new(),
            control_secret: String::new(),
            control_database: PathBuf::from(".vipercapture/control.sqlite3"),
            allow_query_auth: env_flag("VIPERCAPTURE_ALLOW_QUERY_AUTH", true),
            metrics_public: env_flag("VIPERCAPTURE_METRICS_PUBLIC", false),
            schedules_enabled: std::env::var("VIPERCAPTURE_SCHEDULES")
                .map(|v| v != "0")
                .unwrap_or(cfg!(unix)),
            limits: RenderLimits {
                output_bytes: env_usize("VIPERCAPTURE_MAX_OUTPUT_BYTES", 1024 * 1024 * 1024),
                max_pixels: env_usize("VIPERCAPTURE_MAX_PIXELS", 500_000_000) as u64,
                max_full_page_height: env_usize("VIPERCAPTURE_MAX_FULL_PAGE_HEIGHT", 100_000)
                    as u32,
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
    pub schedules: Arc<RwLock<Option<ScheduleService>>>,
    pub render_cache: RenderCache,
    pub startup_error: Arc<RwLock<Option<String>>>,
    pub gpu_hardware_active: Arc<std::sync::atomic::AtomicBool>,
    pub gpu_mode: Arc<RwLock<String>>,
    pub control: Option<Arc<ControlPlane>>,
    pub metrics: Metrics,
}

fn gpu_launch_args(mode: &str, backend: &str) -> Vec<String> {
    if mode == "off" {
        return Vec::new();
    }
    let mut args = vec!["--enable-gpu".to_string()];
    if backend == "vulkan" && cfg!(target_os = "linux") {
        args.push("--use-angle=vulkan".into());
    }
    args
}

fn browser_type(playwright: &Playwright, engine: BrowserEngine) -> BrowserType {
    match engine {
        BrowserEngine::Chromium => playwright.chromium().clone(),
        BrowserEngine::Firefox => playwright.firefox().clone(),
        BrowserEngine::Webkit => playwright.webkit().clone(),
    }
}

async fn launch_browser(
    playwright: &Playwright,
    config: &ServerConfig,
    engine: BrowserEngine,
) -> Result<Browser, playwright_rs::Error> {
    let browser_type = browser_type(playwright, engine);
    let mut options = LaunchOptions::new().headless(true);
    if engine == BrowserEngine::Chromium {
        options = options
            .channel("chromium".into())
            .args(gpu_launch_args(&config.gpu_mode, &config.gpu_backend));
        let mut env: HashMap<String, String> = std::env::vars().collect();
        env.insert("XDG_CACHE_HOME".into(), "/tmp/chromium-cache".into());
        env.insert("XDG_CONFIG_HOME".into(), "/tmp/chromium-config".into());
        options = options.env(env);
    }
    browser_type.launch_with_options(options).await
}

async fn hardware_gpu_active(browser: &Browser) -> bool {
    let Ok(session) = browser.new_browser_cdp_session().await else {
        return false;
    };
    let value = session.send("SystemInfo.getInfo", None).await.ok();
    session.detach().await.ok();
    let Some(value) = value else {
        return false;
    };
    let inner = value.get("result").unwrap_or(&value);
    let gpu = inner.get("gpu");
    let description = gpu
        .map(|v| v.to_string().to_ascii_lowercase())
        .unwrap_or_default();
    if description.contains("swiftshader")
        || description.contains("llvmpipe")
        || description.contains("software rasterizer")
    {
        return false;
    }
    gpu.and_then(|g| g.get("featureStatus"))
        .and_then(|f| f.get("gpu_compositing"))
        .and_then(Value::as_str)
        .is_some_and(|v| v.starts_with("enabled"))
}

pub async fn create_state(
    config: ServerConfig,
) -> Result<AppState, Box<dyn std::error::Error + Send + Sync>> {
    let playwright = Playwright::launch().await?;
    let render_cache = RenderCache::start(
        &config.cache_directory,
        config.cache_ttl_seconds,
        config.cache_max_entries,
        config.cache_max_bytes,
        format!(
            "hosted={};scripts={};max_pixels={}",
            usize::from(config.hosted),
            usize::from(config.allow_scripts),
            config.limits.max_pixels
        ),
    )?;
    let (control_enabled, admin_token, control_secret, control_database) =
        validate_control_configuration()?;
    let mut config = config;
    config.control_enabled = control_enabled;
    config.control_admin_token = admin_token;
    config.control_secret = control_secret;
    config.control_database = control_database;
    let control = if config.control_enabled {
        Some(Arc::new(ControlPlane::create(
            config.control_database.clone(),
            &config.control_secret,
        )?))
    } else {
        None
    };
    let state = AppState {
        capture_slots: Arc::new(Semaphore::new(config.max_concurrency)),
        diff_slots: Arc::new(Semaphore::new(env_usize(
            "VIPERCAPTURE_DIFF_CONCURRENCY",
            1,
        ))),
        async_result_slots: Arc::new(Semaphore::new(env_usize(
            "VIPERCAPTURE_ASYNC_RESULT_CONCURRENCY",
            2,
        ))),
        jobs: Arc::new(RwLock::new(None)),
        schedules: Arc::new(RwLock::new(None)),
        render_cache,
        engine: Arc::new(RenderEngine::new(crate::engine::EngineOptions {
            hosted: config.hosted,
            allow_scripts: config.allow_scripts,
            allow_proxies: Some(config.allow_custom_proxies),
            hardware_video: config.gpu_mode != "off",
            captcha_handler_command: std::env::var("VIPERCAPTURE_CAPTCHA_HANDLER_COMMAND")
                .ok()
                .filter(|v| !v.is_empty()),
        })),
        playwright: Arc::new(playwright),
        browsers: Arc::new(RwLock::new(HashMap::new())),
        browser_cursor: Arc::new(AtomicUsize::new(0)),
        startup_error: Arc::new(RwLock::new(None)),
        gpu_hardware_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        gpu_mode: Arc::new(RwLock::new(config.gpu_mode.clone())),
        control,
        metrics: Metrics::default(),
        config: Arc::new(config),
    };
    // Warm every engine in the background exactly like the Python service:
    // the HTTP listener binds immediately, /ready reports 503 until the first
    // Chromium connects, and the pool grows to its target size asynchronously.
    {
        let warming = state.clone();
        tokio::spawn(async move {
            let mut tasks = Vec::new();
            for engine in [
                BrowserEngine::Chromium,
                BrowserEngine::Firefox,
                BrowserEngine::Webkit,
            ] {
                let target = if engine == BrowserEngine::Chromium {
                    warming.config.browser_pool_size
                } else {
                    1
                };
                for _ in 0..target {
                    let warming = warming.clone();
                    tasks.push(tokio::spawn(async move {
                        let outcome = match tokio::time::timeout(
                            Duration::from_secs(20),
                            launch_browser(warming.playwright.as_ref(), &warming.config, engine),
                        )
                        .await
                        {
                            Ok(Ok(browser)) => {
                                warming
                                    .browsers
                                    .write()
                                    .await
                                    .entry(engine)
                                    .or_default()
                                    .push(browser);
                                None
                            }
                            Ok(Err(error)) => Some(format!(
                                "{} browser unavailable: {}",
                                engine.as_str(),
                                error
                            )),
                            Err(_) => Some(format!(
                                "{} browser unavailable: browser launch timed out",
                                engine.as_str()
                            )),
                        };
                        (engine, outcome)
                    }));
                }
            }
            let mut chromium_ok = false;
            let mut first_error = None;
            for task in tasks {
                if let Ok((engine, outcome)) = task.await {
                    match outcome {
                        None => {
                            if engine == BrowserEngine::Chromium {
                                chromium_ok = true;
                            }
                        }
                        Some(error) => {
                            if error.starts_with("chromium") {
                                first_error.get_or_insert(error);
                            } else if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                    }
                }
            }
            if !chromium_ok {
                if let Some(error) = first_error {
                    *warming.startup_error.write().await = Some(error);
                }
            }
            if chromium_ok && warming.config.gpu_mode != "off" {
                let browser = warming
                    .browsers
                    .read()
                    .await
                    .get(&BrowserEngine::Chromium)
                    .and_then(|v| v.first().cloned());
                if let Some(browser) = browser {
                    warming
                        .gpu_hardware_active
                        .store(hardware_gpu_active(&browser).await, Ordering::SeqCst);
                }
            }
        });
    }
    if state.config.async_jobs_enabled {
        let settings = JobSettings::from_env(state.config.async_workers, true);
        let service = AsyncJobService::create(settings).await?;
        let runtime = state.clone();
        service
            .clone()
            .start_workers(state.config.async_workers, move |payload, job| {
                let runtime = runtime.clone();
                async move { render_job_payload(runtime, payload, job).await }
            })
            .await;
        if !state.config.webhook_secret.is_empty() {
            let webhook_service = service.clone();
            let secret = state.config.webhook_secret.clone();
            let public_url = state.config.public_url.clone();
            let allow_private = state.config.allow_private_webhooks;
            tokio::spawn(async move {
                webhook_service
                    .deliver_webhooks(&secret, &public_url, allow_private)
                    .await;
            });
        }
        if state.config.schedules_enabled {
            let schedule_path = service.data_dir().join("schedules.sqlite3");
            match ScheduleService::create(schedule_path, service.clone(), state.control.clone())
                .await
            {
                Ok(scheduler) => {
                    scheduler.clone().start();
                    *state.schedules.write().await = Some(scheduler);
                }
                Err(error) => return Err(Box::new(error)),
            }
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
                let connected: Vec<Browser> = pool
                    .iter()
                    .filter(|browser| browser.is_connected())
                    .cloned()
                    .collect();
                if !connected.is_empty() {
                    let index =
                        self.browser_cursor.fetch_add(1, Ordering::Relaxed) % connected.len();
                    return Ok(connected[index].clone());
                }
            }
        }
        match tokio::time::timeout(
            Duration::from_secs(20),
            launch_browser(self.playwright.as_ref(), &self.config, engine),
        )
        .await
        {
            Ok(Ok(browser)) => {
                self.browsers
                    .write()
                    .await
                    .entry(engine)
                    .or_default()
                    .push(browser.clone());
                Ok(browser)
            }
            Ok(Err(error)) => Err(RenderError::new(
                "browser_unavailable",
                format!(
                    "The {} browser is not installed or could not start.",
                    engine.as_str()
                ),
                503,
                false,
            )
            .details(json!({"reason":error.to_string()}))),
            Err(_) => Err(RenderError::new(
                "browser_unavailable",
                format!(
                    "The {} browser is not installed or could not start.",
                    engine.as_str()
                ),
                503,
                false,
            )),
        }
    }
    async fn chromium_ready(&self) -> bool {
        self.browsers
            .read()
            .await
            .get(&BrowserEngine::Chromium)
            .is_some_and(|pool| pool.iter().any(|b| b.is_connected()))
    }
}

#[derive(Clone, Debug)]
pub struct RequestId(pub String);

#[derive(Clone, Debug, Default)]
pub struct AuthContext {
    pub project_id: Option<String>,
    pub key_id: Option<String>,
    pub scopes: Vec<String>,
    pub is_admin: bool,
}

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}
fn reserved_project_request_id(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("_project-") {
        rest.len() >= 25
            && rest[..24]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && rest.as_bytes()[24] == b':'
    } else {
        false
    }
}

fn error_response(error: RenderError, request_id: &str) -> Response {
    response_with_request_id(&error, request_id)
}

async fn http_metrics_middleware(
    State(state): State<AppState>,
    request: AxumRequest<axum::body::Body>,
    next: Next,
) -> Response {
    let started = std::time::Instant::now();
    let method = request.method().to_string();
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "unmatched".to_string());
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    let status = response.status().as_u16().to_string();
    if !(path.starts_with("/static/")
        || path.starts_with("/assets/")
        || matches!(
            path.as_str(),
            "/health" | "/ready" | "/__vipercapture__/identity"
        ))
    {
        tracing::info!(
            target: "vipercapture::requests",
            "{method} {path} -> {status} ({} ms)",
            started.elapsed().as_millis()
        );
    }
    state
        .metrics
        .inc(
            "http_requests_total",
            1.0,
            &[("method", &method), ("route", &route), ("status", &status)],
        )
        .await;
    state
        .metrics
        .inc(
            "http_request_duration_seconds_sum",
            started.elapsed().as_secs_f64(),
            &[],
        )
        .await;
    response
}

/// Security headers and framework-error reshaping. Python sets `nosniff`
/// and `frame-ancestors` on every response, and plain framework rejections —
/// unknown routes, wrong methods, over-limit bodies — go out in the same
/// error document shape as application errors rather than as empty or
/// plain-text framework pages.
async fn security_headers_middleware(
    request: AxumRequest<axum::body::Body>,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    // This middleware is outermost, so the RequestId extension does not
    // exist yet on the way in — but the inner request-id middleware always
    // stamps the header on the way out.
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("req_invalid")
        .to_string();
    let headers = response.headers_mut();
    headers
        .entry(axum::http::header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    headers
        .entry(axum::http::header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static("frame-ancestors 'none'"));
    let status = response.status();
    let is_json = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if matches!(status.as_u16(), 405 | 413) && !is_json {
        let (code, message) = if status.as_u16() == 405 {
            ("method_not_allowed", "The request method is not allowed.")
        } else {
            ("limit_exceeded", "The request exceeds an allowed limit.")
        };
        // The replacement document still carries the security headers set
        // above, and a 405 keeps the Allow header axum computed.
        let allow = response.headers().get(axum::http::header::ALLOW).cloned();
        let mut reshaped = crate::error::response_with_request_id(
            &RenderError::new(code, message, status.as_u16(), false),
            &request_id,
        );
        let headers = reshaped.headers_mut();
        headers
            .entry(axum::http::header::X_CONTENT_TYPE_OPTIONS)
            .or_insert(HeaderValue::from_static("nosniff"));
        headers
            .entry(axum::http::header::CONTENT_SECURITY_POLICY)
            .or_insert(HeaderValue::from_static("frame-ancestors 'none'"));
        if let Some(allow) = allow {
            headers.insert(axum::http::header::ALLOW, allow);
        }
        return reshaped;
    }
    response
}

async fn not_found_fallback(request: AxumRequest<axum::body::Body>) -> Response {
    let request_id = request
        .extensions()
        .get::<RequestId>()
        .map(|v| v.0.clone())
        .unwrap_or_else(|| "req_invalid".into());
    error_response(
        RenderError::new(
            "not_found",
            "The requested resource was not found.",
            404,
            false,
        ),
        &request_id,
    )
}

async fn request_id_middleware(mut request: AxumRequest<axum::body::Body>, next: Next) -> Response {
    let supplied = request
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // An id that fails the pattern is replaced, not rejected — the header is
    // a convenience for correlation, never worth failing the request over.
    let id = if valid_request_id(supplied) {
        supplied.to_string()
    } else {
        format!("req_{}", Uuid::new_v4().simple())
    };
    if reserved_project_request_id(&id) {
        return error_response(
            RenderError::new(
                "request_id_reserved",
                "The supplied request id uses a reserved internal namespace.",
                422,
                false,
            ),
            "req_invalid",
        );
    }
    request.extensions_mut().insert(RequestId(id.clone()));
    if request.extensions().get::<AuthContext>().is_none() {
        request.extensions_mut().insert(AuthContext::default());
    }
    let mut response = next.run(request).await;
    if let Ok(value) = HeaderValue::from_str(&id) {
        response.headers_mut().insert("x-request-id", value);
    }
    response
}

/// Releases a project's concurrency lease when the middleware future is
/// dropped — hyper drops in-flight response futures when the client
/// disconnects, and without this the lease would linger until its expiry
/// and eventually lock the project out after enough aborted renders.
struct LeaseReleaseGuard {
    control: std::sync::Arc<crate::control_plane::ControlPlane>,
    project: Option<String>,
}

impl LeaseReleaseGuard {
    async fn release_now(mut self) {
        // Borrow rather than take: if the future is dropped mid-release the
        // guard still holds the project and Drop pops another lease id. The
        // ids within a project are interchangeable, so the end state matches
        // a single completed release either way.
        if let Some(project) = self.project.as_ref() {
            self.control.release(project).await;
        }
        self.project = None;
    }
}

impl Drop for LeaseReleaseGuard {
    fn drop(&mut self) {
        if let Some(project) = self.project.take() {
            let control = self.control.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    control.release(&project).await;
                });
            }
        }
    }
}

/// Same protection for async-job worker leases: a cancelled job's future is
/// dropped by the worker, and without the guard its lease would linger until
/// expiry and count against the project's concurrency the whole time.
struct WorkerLeaseGuard {
    control: std::sync::Arc<crate::control_plane::ControlPlane>,
    lease: Option<crate::control_plane::Lease>,
}

impl Drop for WorkerLeaseGuard {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            let control = self.control.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    control.release_lease(lease).await;
                });
            }
        }
    }
}

async fn auth_middleware(
    State(state): State<AppState>,
    mut request: AxumRequest<axum::body::Body>,
    next: Next,
) -> Response {
    let path = request.uri().path().to_string();
    let method = request.method().clone();
    let protected_api = path.starts_with("/v1") || path == "/take" || path.starts_with("/compat/");
    let signed_render = method == axum::http::Method::GET && path == "/v1/render/signed";
    let signing_token = if state.config.signing_admin_token.is_empty() {
        state.config.signing_secret.as_str()
    } else {
        state.config.signing_admin_token.as_str()
    };
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let signing_admin = method == axum::http::Method::POST
        && path == "/v1/signed-url"
        && !signing_token.is_empty()
        && constant_time_eq(
            authorization.as_bytes(),
            format!("Bearer {signing_token}").as_bytes(),
        );
    let mut auth = AuthContext::default();
    let mut acquired_project: Option<String> = None;
    let control = state.control.clone();
    if state.config.control_enabled
        && constant_time_eq(
            authorization.as_bytes(),
            format!("Bearer {}", state.config.control_admin_token).as_bytes(),
        )
    {
        auth.is_admin = true;
    } else if state.config.control_enabled
        && method != axum::http::Method::OPTIONS
        && protected_api
        && !signed_render
        && !signing_admin
    {
        let request_id = request
            .extensions()
            .get::<RequestId>()
            .map(|v| v.0.clone())
            .unwrap_or_else(|| "req_invalid".into());
        let mut raw = authorization
            .strip_prefix("Bearer ")
            .unwrap_or("")
            .to_string();
        if raw.is_empty() && path == "/take" && state.config.allow_query_auth {
            if let Some(query) = request.uri().query() {
                for pair in query.split('&') {
                    if let Some(value) = pair.strip_prefix("access_key=") {
                        raw = percent_encoding::percent_decode_str(value)
                            .decode_utf8_lossy()
                            .into_owned();
                    }
                }
            }
        }
        let identity = if raw.is_empty() {
            None
        } else {
            match control.as_ref().unwrap().authenticate(&raw).await {
                Ok(identity) => identity,
                Err(error) => return error_response(error, &request_id),
            }
        };
        let Some(identity) = identity else {
            return error_response(
                RenderError::new(
                    "unauthorized",
                    "A valid project API key is required.",
                    401,
                    false,
                ),
                &request_id,
            );
        };
        let uses_render_capacity = path == "/take"
            || path == "/compat/urlbox/v1/render/sync"
            || (path == "/v1/render" && method == axum::http::Method::POST);
        let decision = match control
            .as_ref()
            .unwrap()
            .acquire(&identity, uses_render_capacity)
            .await
        {
            Ok(v) => v,
            Err(error) => return error_response(error, &request_id),
        };
        if !decision.allowed {
            let reason = decision
                .reason
                .unwrap_or_else(|| "rate_limit_exceeded".into());
            let message = if reason == "concurrency_limit_exceeded" {
                "The project concurrency limit was reached."
            } else {
                "The project request rate limit was reached."
            };
            return error_response(
                RenderError::new(&reason, message, 429, true).header(
                    "Retry-After",
                    &decision.retry_after.unwrap_or(1).to_string(),
                ),
                &request_id,
            );
        }
        auth.project_id = Some(identity.project_id.clone());
        auth.key_id = Some(identity.key_id.clone());
        auth.scopes = identity.scopes.clone();
        let required: &[&str] = if path.starts_with("/v1/jobs") || path.ends_with("/async") {
            &["jobs"]
        } else if path.starts_with("/v1/schedules") {
            &["schedules"]
        } else if path.starts_with("/v1/profiles") {
            &["profiles"]
        } else if path.starts_with("/v1/baselines") || path == "/v1/diff" {
            &["baselines"]
        } else if path == "/v1/certification/public-key" {
            &["render", "jobs"]
        } else {
            &["render"]
        };
        if !required
            .iter()
            .any(|scope| auth.scopes.iter().any(|owned| owned == scope))
        {
            if uses_render_capacity {
                control
                    .as_ref()
                    .unwrap()
                    .release(&identity.project_id)
                    .await;
            }
            let names = required.join(", ");
            return error_response(
                RenderError::new(
                    "insufficient_scope",
                    format!("The API key requires one of these scopes: {names}."),
                    403,
                    false,
                ),
                &request_id,
            );
        }
        if uses_render_capacity {
            acquired_project = Some(identity.project_id.clone());
        }
    }
    let lease_guard = acquired_project.as_ref().map(|project| LeaseReleaseGuard {
        control: control.as_ref().unwrap().clone(),
        project: Some(project.clone()),
    });
    request.extensions_mut().insert(auth);
    if state.config.process_role == "worker" && protected_api && !path.starts_with("/v1/admin/") {
        // The lease guard releases the project lease when it drops.
        let request_id = request
            .extensions()
            .get::<RequestId>()
            .map(|v| v.0.clone())
            .unwrap_or_else(|| "req_invalid".into());
        return error_response(
            RenderError::new(
                "worker_only",
                "This process accepts background work only.",
                503,
                false,
            ),
            &request_id,
        );
    }
    let response = next.run(request).await;
    if let Some(guard) = lease_guard {
        guard.release_now().await;
    }
    response
}

fn render_error(error: RenderError, Extension(request_id): &Extension<RequestId>) -> Response {
    error_response(error, &request_id.0)
}

async fn health() -> Json<Value> {
    Json(json!({"ready":true}))
}

async fn ready(State(state): State<AppState>) -> Response {
    let ready = state.chromium_ready().await;
    (if ready {StatusCode::OK} else {StatusCode::SERVICE_UNAVAILABLE}, Json(json!({"ready":ready,"role":state.config.process_role,"async_jobs":state.config.async_jobs_enabled}))).into_response()
}

async fn identity() -> Json<Value> {
    let install_id = sha2::Sha256::digest(env!("CARGO_MANIFEST_DIR").as_bytes());
    Json(
        json!({"service":"vipercapture","install_id":hex::encode(install_id),"pid":std::process::id()}),
    )
}

async fn openapi() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], OPENAPI_JSON).into_response()
}

mod web_console {
    include!(concat!(env!("OUT_DIR"), "/web_console.rs"));
}

fn embedded_static(path: &str) -> Option<&'static [u8]> {
    web_console::STATIC_FILES
        .binary_search_by(|(name, _)| (*name).cmp(path))
        .ok()
        .map(|index| web_console::STATIC_FILES[index].1)
}

/// Serve compiled-in web console bytes with a content-derived ETag so
/// browsers revalidate instead of refetching unchanged assets.
fn embedded_response(path: &str, bytes: &'static [u8], request_headers: &HeaderMap) -> Response {
    let etag = format!("\"{}\"", &hex::encode(sha2::Sha256::digest(bytes))[..32]);
    let matches = request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|tag| tag.trim() == etag || tag.trim() == "*")
        });
    if matches {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let content_type = if mime.type_() == mime_guess::mime::TEXT
        || mime.subtype() == mime_guess::mime::JAVASCRIPT
    {
        format!("{mime}; charset=utf-8")
    } else {
        mime.to_string()
    };
    (
        [(header::CONTENT_TYPE, content_type), (header::ETAG, etag)],
        bytes,
    )
        .into_response()
}

async fn index(request_headers: HeaderMap) -> Response {
    match embedded_static("app/index.html").or(web_console::FALLBACK_INDEX) {
        Some(bytes) => embedded_response("index.html", bytes, &request_headers),
        None => (StatusCode::NOT_FOUND, "frontend not found").into_response(),
    }
}

async fn static_asset(
    axum::extract::Path(path): axum::extract::Path<String>,
    request_headers: HeaderMap,
) -> Response {
    match embedded_static(&path) {
        Some(bytes) => embedded_response(&path, bytes, &request_headers),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn mp4_available() -> bool {
    // Cached process-wide: the answer cannot change at runtime, and probing
    // per request spawned an ffmpeg process on every unauthenticated
    // /app-config call.
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        // Match the Python service conservatively: ffmpeg is considered usable when
        // it is executable and reports libx264. The full encoder probe is still used
        // before video encoding in the render path.
        let executable = std::env::var("VIPERCAPTURE_FFMPEG").unwrap_or_else(|_| "ffmpeg".into());
        let output = std::process::Command::new(&executable)
            .arg("-hide_banner")
            .arg("-encoders")
            .output();
        output.ok().is_some_and(|o| {
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains("libx264")
        })
    })
}

async fn app_config(State(state): State<AppState>) -> Json<Value> {
    let mut outputs: Vec<&str> = [
        "png", "jpeg", "webp", "avif", "pdf", "html", "markdown", "metadata", "webm", "mp4", "gif",
    ]
    .into();
    if !mp4_available() {
        outputs.retain(|v| *v != "mp4");
    }
    Json(json!({
        "version": APP_VERSION.trim(),
        "control_plane": state.config.control_enabled,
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

async fn render_v1(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    body: Bytes,
) -> Response {
    let payload = match RenderRequest::parse_json(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return render_error(
                RenderError::new("invalid_request", error.0, 422, false),
                &request_id,
            );
        }
    };
    render_payload_response(state, payload, &request_id, &auth).await
}

async fn load_profile_state(
    state: &AppState,
    payload: &RenderRequest,
    auth: &AuthContext,
) -> RenderResult<Option<StorageState>> {
    let Some(profile_id) = &payload.profile_id else {
        return Ok(None);
    };
    let Some(control) = state.control.clone() else {
        return Err(RenderError::new(
            "profiles_disabled",
            "Persistent browser profiles are disabled.",
            503,
            false,
        ));
    };
    if state.config.control_enabled && !auth.is_admin {
        let Some(project_id) = auth.project_id.as_deref() else {
            return Err(RenderError::new(
                "profile_not_found",
                "The browser profile was not found.",
                404,
                false,
            ));
        };
        if !control.is_owner("profile", profile_id, project_id).await? {
            return Err(RenderError::new(
                "profile_not_found",
                "The browser profile was not found.",
                404,
                false,
            ));
        }
    }
    let Some(document) = control.get_profile_any(profile_id).await? else {
        return Err(RenderError::new(
            "profile_not_found",
            "The browser profile was not found.",
            404,
            false,
        ));
    };
    let state = serde_json::from_value::<StorageState>(document).map_err(|_| {
        RenderError::new(
            "profile_not_found",
            "The browser profile was not found.",
            404,
            false,
        )
    })?;
    Ok(Some(state))
}
async fn persist_profile_state(
    state: &AppState,
    payload: &RenderRequest,
    saved: Option<StorageState>,
) -> RenderResult<()> {
    if !payload.save_profile || payload.profile_id.is_none() {
        return Ok(());
    }
    let Some(saved) = saved else { return Ok(()) };
    let Some(control) = state.control.clone() else {
        return Err(RenderError::new(
            "profiles_disabled",
            "Persistent browser profiles are disabled.",
            503,
            false,
        ));
    };
    let document = serde_json::to_value(saved).map_err(|e| RenderError::internal(e.to_string()))?;
    if !control
        .put_profile_any(payload.profile_id.as_deref().unwrap_or_default(), &document)
        .await?
    {
        return Err(RenderError::new(
            "profile_not_found",
            "The browser profile was not found.",
            404,
            false,
        ));
    }
    Ok(())
}

async fn render_payload_response(
    state: AppState,
    payload: RenderRequest,
    request_id: &Extension<RequestId>,
    auth: &AuthContext,
) -> Response {
    if payload.delivery.webhook_url.is_some() {
        return render_error(
            RenderError::new(
                "delivery_requires_async_job",
                "Webhook delivery is accepted only by POST /v1/jobs.",
                422,
                false,
            ),
            &request_id,
        );
    }
    if payload.output == OutputFormat::Mp4 && !mp4_available() {
        return render_error(
            RenderError::new(
                "video_encoder_unavailable",
                "MP4 encoding requires ffmpeg with libx264 support.",
                503,
                true,
            ),
            &request_id,
        );
    }
    let cache_namespace: Option<&str> = auth.project_id.as_deref();
    let mut artifact = if payload.cache {
        state.render_cache.get(&payload, cache_namespace).await
    } else {
        None
    };
    let mut cache_hit = artifact.is_some();
    let mut queue_ms = 0u64;
    let mut render_ms = 0u64;
    if artifact.is_none() {
        let queue_started = Instant::now();
        let permit = match tokio::time::timeout(
            Duration::from_secs(CAPTURE_QUEUE_TIMEOUT_SECONDS),
            state.capture_slots.clone().acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => permit,
            _ => {
                return render_error(
                    RenderError::new("capture_queue_busy", "The render queue is busy.", 503, true),
                    &request_id,
                );
            }
        };
        queue_ms = queue_started.elapsed().as_millis() as u64;
        let browser = match state.browser_for(payload.engine).await {
            Ok(browser) => browser,
            Err(error) => {
                drop(permit);
                return render_error(error, &request_id);
            }
        };
        // Repeat the cache lookup after queueing. Concurrent identical renders may
        // have populated the entry while this request waited for a capture slot.
        if payload.cache {
            artifact = state.render_cache.get(&payload, cache_namespace).await;
            cache_hit = artifact.is_some();
        }
        if artifact.is_none() {
            let render_started = Instant::now();
            let profile_state = match load_profile_state(&state, &payload, auth).await {
                Ok(v) => v,
                Err(error) => {
                    drop(permit);
                    return render_error(error, &request_id);
                }
            };
            let result = state
                .engine
                .render_with_profile_state(
                    &browser,
                    &payload,
                    &state.config.limits,
                    profile_state.as_ref(),
                )
                .await;
            drop(permit);
            match result {
                Ok((rendered, saved_state)) => {
                    render_ms = render_started.elapsed().as_millis() as u64;
                    if let Err(error) = persist_profile_state(&state, &payload, saved_state).await {
                        return render_error(error, &request_id);
                    }
                    if payload.cache {
                        state
                            .render_cache
                            .put(&payload, &rendered, cache_namespace)
                            .await;
                    }
                    artifact = Some(rendered);
                }
                Err(mut error) => {
                    if !browser.is_connected() {
                        // Drop disconnected pool members. The next request lazily replaces them.
                        if let Some(pool) = state.browsers.write().await.get_mut(&payload.engine) {
                            pool.retain(|item| item.is_connected());
                        }
                    }
                    error
                        .headers
                        .push(("X-ViperCapture-Queue-Ms".into(), queue_ms.to_string()));
                    return render_error(error, &request_id);
                }
            }
        } else {
            drop(permit);
        }
    }
    let artifact = artifact.expect("artifact populated above");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&artifact.media_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", artifact.filename))
            .unwrap_or(HeaderValue::from_static("attachment")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    for (name, value) in [
        ("X-ViperCapture-Queue-Ms", queue_ms.to_string()),
        ("X-ViperCapture-Render-Ms", render_ms.to_string()),
        (
            "X-ViperCapture-Cache",
            if payload.cache {
                if cache_hit { "hit" } else { "miss" }
            } else {
                "disabled"
            }
            .to_string(),
        ),
        (
            "X-ViperCapture-Profile",
            payload.profile.as_str().to_string(),
        ),
    ] {
        headers.insert(
            header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            HeaderValue::from_str(&value).unwrap(),
        );
    }
    for (key, header_name) in [
        ("width", "X-ViperCapture-Width"),
        ("height", "X-ViperCapture-Height"),
        ("navigation_status", "X-ViperCapture-Navigation-Status"),
        ("encode_ms", "X-ViperCapture-Encode-Ms"),
    ] {
        if let Some(value) = artifact.metadata.get(key).and_then(Value::as_f64) {
            headers.insert(
                header::HeaderName::from_bytes(header_name.as_bytes()).unwrap(),
                HeaderValue::from_str(&value.round().to_string()).unwrap(),
            );
        }
    }
    if !headers.contains_key("X-ViperCapture-Encode-Ms") {
        headers.insert(
            header::HeaderName::from_static("x-vipercapture-encode-ms"),
            HeaderValue::from_static("0"),
        );
    }
    {
        let output = payload.recorded_output_type();
        let cache_label = if cache_hit {
            "hit"
        } else if payload.cache {
            "miss"
        } else {
            "disabled"
        };
        state
            .metrics
            .inc(
                "renders_total",
                1.0,
                &[("output", output), ("cache", cache_label)],
            )
            .await;
        state
            .metrics
            .inc(
                "render_seconds_sum",
                render_ms as f64 / 1000.0,
                &[("output", output)],
            )
            .await;
        state
            .metrics
            .inc("queue_seconds_sum", queue_ms as f64 / 1000.0, &[])
            .await;
    }
    (StatusCode::OK, headers, artifact.body).into_response()
}

async fn screenshotone_compatible(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    match crate::compatibility::screenshotone_request(&query) {
        Ok(payload) => render_payload_response(state, payload, &request_id, &auth).await,
        Err(message) => render_error(
            RenderError::new("compatibility_options_invalid", message, 422, false),
            &request_id,
        ),
    }
}

async fn urlbox_compatible_sync(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    body: Bytes,
) -> Response {
    let document: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return render_error(
                RenderError::new(
                    "compatibility_options_invalid",
                    error.to_string(),
                    422,
                    false,
                ),
                &request_id,
            );
        }
    };
    match crate::compatibility::urlbox_request(document) {
        Ok(payload) => render_payload_response(state, payload, &request_id, &auth).await,
        Err(message) => render_error(
            RenderError::new("compatibility_options_invalid", message, 422, false),
            &request_id,
        ),
    }
}

async fn render_job_payload(
    state: AppState,
    payload: RenderRequest,
    job: JobRecord,
) -> Result<(crate::engine::RenderArtifact, u64), RenderError> {
    let project_lease = if let Some(project_id) = project_id_from_job_request(&job.request_id) {
        if let Some(control) = state.control.clone() {
            match control.acquire_worker(project_id).await? {
                Some(lease) => Some((control, lease)),
                None => {
                    return Err(RenderError::new(
                        "job_deferred",
                        "The project concurrency limit was reached.",
                        503,
                        true,
                    ));
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    let mut guard = project_lease.map(|(control, lease)| WorkerLeaseGuard {
        control,
        lease: Some(lease),
    });
    let result = render_job_payload_inner(state.clone(), payload, job.clone()).await;
    if let Some(guard) = guard.as_mut() {
        // Clone rather than take: if the future is dropped mid-release the
        // guard still holds the lease and Drop completes the release.
        if let Some(lease) = guard.lease.clone() {
            guard.control.clone().release_lease(lease).await;
        }
        guard.lease = None;
    }
    result
}
async fn render_job_payload_inner(
    state: AppState,
    payload: RenderRequest,
    job: JobRecord,
) -> Result<(crate::engine::RenderArtifact, u64), RenderError> {
    if payload.cache {
        if let Some(cached) = state
            .render_cache
            .get(&payload, project_id_from_job_request(&job.request_id))
            .await
        {
            if let Some(service) = state.jobs.read().await.clone() {
                service
                    .record_log(
                        &job.id,
                        "info",
                        "render.cache_hit",
                        "Served from render cache.",
                        job.attempt_count,
                    )
                    .await;
            }
            return Ok((cached, 0));
        }
    }
    if !state.chromium_ready().await && payload.engine == BrowserEngine::Chromium {
        return Err(RenderError::new(
            "browser_unavailable",
            "The chromium browser is not installed or could not start.",
            503,
            true,
        ));
    }
    let permit = state
        .capture_slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| {
            RenderError::new("capture_queue_busy", "The render queue is busy.", 503, true)
        })?;
    let browser = state.browser_for(payload.engine).await?;
    let render_started = Instant::now();
    let profile_state = match load_profile_state(
        &state,
        &payload,
        &AuthContext {
            is_admin: true,
            ..AuthContext::default()
        },
    )
    .await
    {
        Ok(v) => v,
        Err(error) => return Err(error),
    };
    let result = state
        .engine
        .render_with_profile_state(
            &browser,
            &payload,
            &state.config.limits,
            profile_state.as_ref(),
        )
        .await;
    drop(permit);
    match result {
        Ok((artifact, saved_state)) => {
            let render_ms = render_started.elapsed().as_millis() as u64;
            persist_profile_state(&state, &payload, saved_state).await?;
            if payload.cache {
                state
                    .render_cache
                    .put(
                        &payload,
                        &artifact,
                        project_id_from_job_request(&job.request_id),
                    )
                    .await;
            }
            Ok((artifact, render_ms))
        }
        Err(error) => Err(error),
    }
}

async fn validate_webhook_target(config: &ServerConfig, url: &url::Url) -> RenderResult<()> {
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(RenderError::new(
            "webhook_url_invalid",
            "The webhook URL must use HTTP or HTTPS.",
            422,
            false,
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RenderError::new(
            "webhook_url_invalid",
            "Webhook URLs may not contain credentials.",
            422,
            false,
        ));
    }
    let host_raw = url.host_str().unwrap_or_default();
    let host = host_raw
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host_raw);
    let port = url
        .port_or_known_default()
        .unwrap_or(if url.scheme() == "https" { 443 } else { 80 });
    let addresses = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| {
        RenderError::new(
            "webhook_url_not_public",
            "The webhook hostname could not be resolved safely.",
            422,
            false,
        )
    })?
    .map_err(|_| {
        RenderError::new(
            "webhook_url_not_public",
            "The webhook hostname could not be resolved safely.",
            422,
            false,
        )
    })?;
    let ips: Vec<std::net::IpAddr> = addresses.map(|addr| addr.ip()).collect();
    if ips.is_empty()
        || (!config.allow_private_webhooks
            && !ips.iter().all(|ip| crate::net_policy::ip_is_public(*ip)))
    {
        return Err(RenderError::new(
            "webhook_url_not_public",
            "Private and non-public webhook URLs are blocked.",
            422,
            false,
        ));
    }
    Ok(())
}
fn project_request_id(auth: &AuthContext, value: &str) -> String {
    auth.project_id
        .as_ref()
        .map(|project| format!("_project-{project}:{value}"))
        .unwrap_or_else(|| value.into())
}
fn project_id_from_job_request(value: &str) -> Option<&str> {
    let rest = value.strip_prefix("_project-")?;
    let (project, _) = rest.split_once(':')?;
    if project.len() == 24 && project.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(project)
    } else {
        None
    }
}
fn job_ownership_ttl() -> i64 {
    (env_usize("VIPERCAPTURE_JOB_QUEUE_TTL_SECONDS", 900)
        + env_usize("VIPERCAPTURE_JOB_RESULT_TTL_SECONDS", 3600)
        + env_usize("VIPERCAPTURE_JOB_METADATA_TTL_SECONDS", 86400)) as i64
}
async fn validate_profile_access(
    state: &AppState,
    payload: &RenderRequest,
    auth: &AuthContext,
) -> RenderResult<()> {
    let _ = load_profile_state(state, payload, auth).await?;
    Ok(())
}
async fn check_job_access(state: &AppState, job_id: &str, auth: &AuthContext) -> RenderResult<()> {
    if state.config.control_enabled && !auth.is_admin {
        let Some(control) = state.control.clone() else {
            return Ok(());
        };
        let Some(project_id) = auth.project_id.as_deref() else {
            return Err(RenderError::new(
                "job_not_found",
                "The async job was not found.",
                404,
                false,
            ));
        };
        if !control.is_owner("job", job_id, project_id).await? {
            return Err(RenderError::new(
                "job_not_found",
                "The async job was not found.",
                404,
                false,
            ));
        }
    }
    Ok(())
}

async fn validate_job_delivery(state: &AppState, payload: &RenderRequest) -> RenderResult<()> {
    if let Some(url) = &payload.delivery.webhook_url {
        if state.config.webhook_secret.len() < 32 {
            return Err(RenderError::new(
                "webhooks_disabled",
                "Webhook delivery is disabled for this ViperCapture instance.",
                503,
                false,
            ));
        }
        let parsed = url::Url::parse(url).map_err(|_| {
            RenderError::new(
                "webhook_url_invalid",
                "The webhook URL must use HTTP or HTTPS.",
                422,
                false,
            )
        })?;
        validate_webhook_target(&state.config, &parsed).await?;
    }
    Ok(())
}
fn validate_idempotency_key(value: &str) -> RenderResult<()> {
    let valid = !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(RenderError::new(
            "idempotency_key_invalid",
            "Idempotency-Key must contain 1 to 128 safe characters.",
            422,
            false,
        ))
    }
}
async fn job_service(state: &AppState) -> RenderResult<AsyncJobService> {
    state.jobs.read().await.clone().ok_or_else(|| {
        RenderError::new(
            "async_jobs_disabled",
            "Async jobs are disabled for this ViperCapture instance.",
            503,
            false,
        )
    })
}

async fn create_render_job(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let payload = match RenderRequest::parse_json(&body) {
        Ok(v) => v,
        Err(e) => {
            return render_error(
                RenderError::new("invalid_request", e.0, 422, false),
                &request_id,
            );
        }
    };
    if let Err(error) = validate_job_delivery(&state, &payload).await {
        return render_error(error, &request_id);
    }
    if let Err(error) = validate_profile_access(&state, &payload, &auth).await {
        return render_error(error, &request_id);
    }
    let idempotency_key = headers.get("idempotency-key").and_then(|v| v.to_str().ok());
    if let Some(key) = idempotency_key
        && let Err(error) = validate_idempotency_key(key)
    {
        return render_error(error, &request_id);
    }
    let namespaced_id = project_request_id(&auth, &request_id.0.0);
    let namespaced_key = idempotency_key.map(|key| project_request_id(&auth, key));
    match service
        .submit(&payload, &namespaced_id, namespaced_key.as_deref(), None)
        .await
    {
        Ok(job) => {
            if let (Some(control), Some(project)) =
                (state.control.clone(), auth.project_id.as_deref())
            {
                let _ = control
                    .own("job", &job.id, project, Some(job_ownership_ttl()))
                    .await;
            }
            let document = public_job_document(&job);
            let mut response = (StatusCode::ACCEPTED, Json(document)).into_response();
            response.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&format!("/v1/jobs/{}", job.id)).unwrap(),
            );
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            response
        }
        Err(error) => render_error(error, &request_id),
    }
}

fn bulk_error_result(index: usize, id: Option<&str>, error: &RenderError) -> Value {
    json!({"index":index,"id":id,"status":error.status_code,"accepted":false,"job":null,"error":{"code":error.code,"message":error.message,"retryable":error.retryable,"details":error.details}})
}
fn parse_bulk_request(
    body: &[u8],
) -> Result<Vec<(Option<String>, Option<String>, RenderRequest)>, RenderError> {
    let document: Value = serde_json::from_slice(body)
        .map_err(|e| RenderError::new("invalid_request", e.to_string(), 422, false))?;
    let object = document.as_object().ok_or_else(|| {
        RenderError::new(
            "invalid_request",
            "request body must be a JSON object",
            422,
            false,
        )
    })?;
    if object.keys().any(|key| key != "items") {
        return Err(RenderError::new(
            "invalid_request",
            "unsupported bulk request field",
            422,
            false,
        ));
    }
    let Some(items) = object.get("items").and_then(Value::as_array) else {
        return Err(RenderError::new(
            "invalid_request",
            "items must contain 1 through 100 entries",
            422,
            false,
        ));
    };
    if items.is_empty() || items.len() > 100 {
        return Err(RenderError::new(
            "invalid_request",
            "items must contain 1 through 100 entries",
            422,
            false,
        ));
    }
    let mut output = Vec::new();
    for item in items {
        let object = item.as_object().ok_or_else(|| {
            RenderError::new("invalid_request", "bulk items must be objects", 422, false)
        })?;
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "id" | "idempotency_key" | "render"))
        {
            return Err(RenderError::new(
                "invalid_request",
                "unsupported bulk item field",
                422,
                false,
            ));
        }
        let id = object.get("id").and_then(Value::as_str).map(str::to_string);
        if id.as_ref().is_some_and(|v| v.is_empty() || v.len() > 128) {
            return Err(RenderError::new(
                "invalid_request",
                "bulk item ids must contain 1 to 128 characters",
                422,
                false,
            ));
        }
        let key = object
            .get("idempotency_key")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(key) = &key {
            validate_idempotency_key(key)?;
        }
        let render_value = object.get("render").cloned().ok_or_else(|| {
            RenderError::new("invalid_request", "bulk items require render", 422, false)
        })?;
        let render = RenderRequest::validate_value(render_value)
            .map_err(|e| RenderError::new("invalid_request", e.0, 422, false))?;
        output.push((id, key, render));
    }
    Ok(output)
}
fn bulk_internal_key(kind: &str, key: &str, suffix: &str) -> String {
    format!("@bulk-{kind}:{}:{key}{suffix}", key.len())
}
fn canonical_bulk_payload(items: &[(Option<String>, Option<String>, RenderRequest)]) -> Vec<u8> {
    let values:Vec<Value>=items.iter().map(|(id,key,render)|json!({"id":id,"idempotency_key":key,"render":crate::contract::canonical_render_document(render,false)})).collect();
    crate::contract::canonical_json_string(&json!({"items":values})).into_bytes()
}

async fn create_bulk_render_jobs(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let items = match parse_bulk_request(&body) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let bulk_key = headers.get("idempotency-key").and_then(|v| v.to_str().ok());
    if let Some(key) = bulk_key {
        if let Err(error) = validate_idempotency_key(key) {
            return render_error(error, &request_id);
        }
        if items.iter().any(|(_, item_key, _)| item_key.is_some()) {
            return render_error(
                RenderError::new(
                    "idempotency_key_ambiguous",
                    "Use either the Idempotency-Key header or per-item idempotency keys, not both.",
                    422,
                    false,
                ),
                &request_id,
            );
        }
    }
    let bulk_fingerprint = bulk_key.map(|_| {
        service
            .cipher()
            .fingerprint_bytes(&canonical_bulk_payload(&items))
    });
    if let (Some(key), Some(fingerprint)) = (bulk_key, bulk_fingerprint.as_ref()) {
        let envelope = project_request_id(&auth, &bulk_internal_key("envelope", key, ""));
        if let Err(error) = service.claim_bulk_idempotency(&envelope, fingerprint).await {
            return render_error(error, &request_id);
        }
    }
    let mut results = Vec::new();
    let mut failures = 0usize;
    for (index, (id, item_key, payload)) in items.iter().enumerate() {
        let accepted = (async {
            validate_job_delivery(&state, payload).await?;
            validate_profile_access(&state, payload, &auth).await?;
            let derived = if let Some(key) = bulk_key {
                bulk_internal_key("header-item", key, &format!(":{index}"))
            } else {
                item_key
                    .as_ref()
                    .map(|v| format!("@bulk-item:{v}"))
                    .unwrap_or_default()
            };
            let derived = if derived.is_empty() {
                derived
            } else {
                project_request_id(&auth, &derived)
            };
            let idempotency = if derived.is_empty() {
                None
            } else {
                Some(derived.as_str())
            };
            let job = service
                .submit(
                    payload,
                    &project_request_id(&auth, &format!("{}-{}", request_id.0.0, index + 1)),
                    idempotency,
                    bulk_fingerprint.clone(),
                )
                .await?;
            if let (Some(control), Some(project)) =
                (state.control.clone(), auth.project_id.as_deref())
            {
                control
                    .own("job", &job.id, project, Some(job_ownership_ttl()))
                    .await?;
            }
            Ok::<JobRecord, RenderError>(job)
        })
        .await;
        match accepted{
            Ok(job)=>results.push(json!({"index":index,"id":id,"status":202,"accepted":true,"job":public_job_document(&job),"error":null})),
            Err(error)=>{failures+=1;results.push(bulk_error_result(index,id.as_deref(),&error));}
        }
    }
    let mut response=Json(json!({"count":results.len(),"accepted":results.len()-failures,"failed":failures,"results":results})).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn urlbox_compatible_async(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    body: Bytes,
) -> Response {
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let document: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return render_error(
                RenderError::new(
                    "compatibility_options_invalid",
                    error.to_string(),
                    422,
                    false,
                ),
                &request_id,
            );
        }
    };
    let payload = match crate::compatibility::urlbox_request(document) {
        Ok(payload) => payload,
        Err(message) => {
            return render_error(
                RenderError::new("compatibility_options_invalid", message, 422, false),
                &request_id,
            );
        }
    };
    if let Err(error) = validate_job_delivery(&state, &payload).await {
        return render_error(error, &request_id);
    }
    if let Err(error) = validate_profile_access(&state, &payload, &auth).await {
        return render_error(error, &request_id);
    }
    match service
        .submit(
            &payload,
            &project_request_id(&auth, &request_id.0.0),
            None,
            None,
        )
        .await
    {
        Ok(job) => {
            if let (Some(control), Some(project)) =
                (state.control.clone(), auth.project_id.as_deref())
            {
                let _ = control
                    .own("job", &job.id, project, Some(job_ownership_ttl()))
                    .await;
            }
            let document = public_job_document(&job);
            let mut response = (StatusCode::ACCEPTED, Json(document)).into_response();
            response.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&format!("/v1/jobs/{}", job.id)).unwrap(),
            );
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            response
        }
        Err(error) => render_error(error, &request_id),
    }
}

fn valid_job_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok()
}
async fn read_render_job(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(job_id): axum::extract::Path<String>,
) -> Response {
    if !valid_job_id(&job_id) {
        return render_error(
            RenderError::new("invalid_request", "job_id must be a valid UUID", 422, false),
            &request_id,
        );
    }
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    if let Err(error) = check_job_access(&state, &job_id, &auth).await {
        return render_error(error, &request_id);
    }
    match service.get(&job_id).await {
        Ok(Some(job)) => {
            let mut r = Json(public_job_document(&job)).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Ok(None) => render_error(
            RenderError::new("job_not_found", "The async job was not found.", 404, false),
            &request_id,
        ),
        Err(error) => render_error(error, &request_id),
    }
}
async fn cancel_render_job(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(job_id): axum::extract::Path<String>,
) -> Response {
    if !valid_job_id(&job_id) {
        return render_error(
            RenderError::new("invalid_request", "job_id must be a valid UUID", 422, false),
            &request_id,
        );
    }
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    if let Err(error) = check_job_access(&state, &job_id, &auth).await {
        return render_error(error, &request_id);
    }
    match service.cancel(&job_id).await {
        Ok(Some(job)) => {
            let mut r = Json(public_job_document(&job)).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Ok(None) => render_error(
            RenderError::new("job_not_found", "The async job was not found.", 404, false),
            &request_id,
        ),
        Err(error) => render_error(error, &request_id),
    }
}
async fn list_render_jobs(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 100);
    let after = query.get("after").map(String::as_str);
    let status = query.get("status").map(String::as_str);
    match service
        .list(
            limit + 1,
            after,
            status,
            if state.config.control_enabled && !auth.is_admin {
                auth.project_id.as_deref()
            } else {
                None
            },
        )
        .await
    {
        Ok(mut records) => {
            let has_more = records.len() > limit;
            records.truncate(limit);
            let next = if has_more {
                records.last().map(job_cursor)
            } else {
                None
            };
            let jobs: Vec<Value> = records.iter().map(public_job_document).collect();
            let mut r =
                Json(json!({"count":jobs.len(),"jobs":jobs,"next_cursor":next})).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(error) => render_error(error, &request_id),
    }
}
async fn read_render_job_logs(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(job_id): axum::extract::Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !valid_job_id(&job_id) {
        return render_error(
            RenderError::new("invalid_request", "job_id must be a valid UUID", 422, false),
            &request_id,
        );
    }
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    if let Err(error) = check_job_access(&state, &job_id, &auth).await {
        return render_error(error, &request_id);
    }
    let job = match service.get(&job_id).await {
        Ok(Some(job)) => job,
        Ok(None) => {
            return render_error(
                RenderError::new("job_not_found", "The async job was not found.", 404, false),
                &request_id,
            );
        }
        Err(e) => return render_error(e, &request_id),
    };
    let after = query.get("after").and_then(|v| v.parse::<i64>().ok());
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(200)
        .clamp(1, 500);
    match service.logs(&job_id, after, limit + 1).await {
        Ok(mut entries) => {
            let has_more = entries.len() > limit;
            entries.truncate(limit);
            let next_after = entries.last().map(|e| e.seq).or(after);
            let logs: Vec<Value> = entries.iter().map(public_job_log_entry).collect();
            let webhook_pending =
                job.webhook_payload.is_some() && job.webhook_event_status.is_some();
            let mut r=Json(json!({"job_id":job.id,"status":job.status,"webhook_pending":webhook_pending,"count":logs.len(),"logs":logs,"next_after":next_after,"has_more":has_more})).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(error) => render_error(error, &request_id),
    }
}
async fn read_render_job_result(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(job_id): axum::extract::Path<String>,
) -> Response {
    if !valid_job_id(&job_id) {
        return render_error(
            RenderError::new("invalid_request", "job_id must be a valid UUID", 422, false),
            &request_id,
        );
    }
    let service = match job_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    if let Err(error) = check_job_access(&state, &job_id, &auth).await {
        return render_error(error, &request_id);
    }
    let job = match service.get(&job_id).await {
        Ok(Some(job)) => job,
        Ok(None) => {
            return render_error(
                RenderError::new("job_not_found", "The async job was not found.", 404, false),
                &request_id,
            );
        }
        Err(e) => return render_error(e, &request_id),
    };
    if job.status == "expired" && job.error_code.as_deref() == Some("async_result_expired") {
        return render_error(
            RenderError::new(
                "async_result_expired",
                "The async job result is no longer available.",
                410,
                false,
            ),
            &request_id,
        );
    }
    if job.status != "succeeded" {
        let retryable = matches!(job.status.as_str(), "queued" | "running");
        let mut error = RenderError::new(
            "job_not_ready",
            "The async job result is not available.",
            409,
            retryable,
        )
        .details(json!({"status":job.status}));
        if retryable {
            error = error.header("Retry-After", "1");
        }
        return render_error(error, &request_id);
    }
    let permit = match state.async_result_slots.clone().acquire_owned().await {
        Ok(v) => v,
        Err(_) => {
            return render_error(
                RenderError::new(
                    "job_not_ready",
                    "The async job result is not available.",
                    409,
                    true,
                ),
                &request_id,
            );
        }
    };
    let result = service.result(&job).await;
    drop(permit);
    let artifact = match result {
        Ok(Some(v)) => v,
        Ok(None) => {
            return render_error(
                RenderError::new(
                    "async_result_expired",
                    "The async job result is no longer available.",
                    410,
                    false,
                ),
                &request_id,
            );
        }
        Err(e) => return render_error(e, &request_id),
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&artifact.1)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", artifact.2))
            .unwrap_or(HeaderValue::from_static("attachment")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    (StatusCode::OK, headers, artifact.0).into_response()
}

fn validate_ttl(value: Option<&Value>) -> Result<Option<i64>, RenderError> {
    let Some(value) = value else { return Ok(None) };
    let Some(ttl) = value.as_i64() else {
        return Err(RenderError::new(
            "invalid_request",
            "ttl_seconds must be between 60 and 31536000",
            422,
            false,
        ));
    };
    if !(60..=31_536_000).contains(&ttl) {
        return Err(RenderError::new(
            "invalid_request",
            "ttl_seconds must be between 60 and 31536000",
            422,
            false,
        ));
    }
    Ok(Some(ttl))
}
fn validate_storage_state_document(value: &Value) -> Result<Value, RenderError> {
    let object = value.as_object().ok_or_else(|| {
        RenderError::new(
            "invalid_request",
            "storage_state must be an object",
            422,
            false,
        )
    })?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "cookies" | "origins"))
    {
        return Err(RenderError::new(
            "invalid_request",
            "storage_state contains an unsupported field",
            422,
            false,
        ));
    }
    let cookies = object
        .get("cookies")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let origins = object
        .get("origins")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let normalized = json!({"cookies":cookies,"origins":origins});
    serde_json::from_value::<StorageState>(normalized.clone()).map_err(|e| {
        RenderError::new(
            "invalid_request",
            format!("storage_state is invalid: {e}"),
            422,
            false,
        )
    })?;
    Ok(normalized)
}
async fn store_profile(
    state: &AppState,
    auth: &AuthContext,
    storage_state: Value,
    ttl_seconds: Option<i64>,
    action: &str,
) -> RenderResult<String> {
    let Some(control) = state.control.clone() else {
        return Err(RenderError::new(
            "profiles_disabled",
            "Project authentication is required for profiles.",
            503,
            false,
        ));
    };
    let Some(project_id) = auth.project_id.as_deref() else {
        return Err(RenderError::new(
            "project_required",
            "Use a project API key to create a profile.",
            422,
            false,
        ));
    };
    let mut raw = [0u8; 24];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut raw);
    let profile_id = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, raw)
        .replace('-', "_");
    control
        .put_profile(project_id, &profile_id, &storage_state, ttl_seconds, None)
        .await?;
    control
        .audit(
            Some(project_id),
            auth.key_id.as_deref().unwrap_or("unknown"),
            action,
            Some(&profile_id),
        )
        .await?;
    Ok(profile_id)
}
async fn create_profile(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    body: Bytes,
) -> Response {
    let document: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return render_error(
                RenderError::new("invalid_request", e.to_string(), 422, false),
                &request_id,
            );
        }
    };
    let Some(object) = document.as_object() else {
        return render_error(
            RenderError::new(
                "invalid_request",
                "request body must be a JSON object",
                422,
                false,
            ),
            &request_id,
        );
    };
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "storage_state" | "ttl_seconds"))
    {
        return render_error(
            RenderError::new("invalid_request", "unsupported profile field", 422, false),
            &request_id,
        );
    }
    let Some(storage) = object.get("storage_state") else {
        return render_error(
            RenderError::new("invalid_request", "storage_state is required", 422, false),
            &request_id,
        );
    };
    let storage = match validate_storage_state_document(storage) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let ttl = match validate_ttl(object.get("ttl_seconds")) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match store_profile(&state, &auth, storage, ttl, "profile.created").await {
        Ok(id) => {
            let mut r =
                (StatusCode::CREATED, Json(json!({"id":id,"expires_in":ttl}))).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn import_profile(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    body: Bytes,
) -> Response {
    let document: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return render_error(
                RenderError::new("invalid_request", e.to_string(), 422, false),
                &request_id,
            );
        }
    };
    let Some(object) = document.as_object() else {
        return render_error(
            RenderError::new(
                "invalid_request",
                "request body must be a JSON object",
                422,
                false,
            ),
            &request_id,
        );
    };
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "content" | "format" | "origin" | "ttl_seconds"
        )
    }) {
        return render_error(
            RenderError::new(
                "invalid_request",
                "unsupported profile import field",
                422,
                false,
            ),
            &request_id,
        );
    }
    let Some(content) = object.get("content").and_then(Value::as_str) else {
        return render_error(
            RenderError::new("invalid_request", "content is required", 422, false),
            &request_id,
        );
    };
    if content.is_empty() {
        return render_error(
            RenderError::new("invalid_request", "content is required", 422, false),
            &request_id,
        );
    }
    let format = object
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("auto");
    let origin = object.get("origin").and_then(Value::as_str);
    if origin.is_some_and(|v| v.len() > 2048) {
        return render_error(
            RenderError::new("invalid_request", "origin is too long", 422, false),
            &request_id,
        );
    }
    let ttl = match validate_ttl(object.get("ttl_seconds")) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let imported = match crate::session_import::import_storage_state(content, format, origin) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let storage = match validate_storage_state_document(&imported) {
        Ok(v) => v,
        Err(_) => {
            return render_error(
                RenderError::new(
                    "session_import_invalid",
                    "The browser session export does not match the selected format.",
                    422,
                    false,
                ),
                &request_id,
            );
        }
    };
    let cookies = storage["cookies"].as_array().map(Vec::len).unwrap_or(0);
    let origins = storage["origins"].as_array().map(Vec::len).unwrap_or(0);
    match store_profile(&state, &auth, storage, ttl, "profile.imported").await {
        Ok(id) => {
            let mut r = (
                StatusCode::CREATED,
                Json(json!({"id":id,"expires_in":ttl,"cookies":cookies,"origins":origins})),
            )
                .into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn delete_profile(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(profile_id): axum::extract::Path<String>,
) -> Response {
    let Some(control) = state.control.clone() else {
        return render_error(
            RenderError::new(
                "profiles_disabled",
                "Project authentication is required for profiles.",
                503,
                false,
            ),
            &request_id,
        );
    };
    let Some(project_id) = auth.project_id.as_deref() else {
        return render_error(
            RenderError::new(
                "profile_not_found",
                "The browser profile was not found.",
                404,
                false,
            ),
            &request_id,
        );
    };
    if !match control.is_owner("profile", &profile_id, project_id).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    } {
        return render_error(
            RenderError::new(
                "profile_not_found",
                "The browser profile was not found.",
                404,
                false,
            ),
            &request_id,
        );
    }
    match control.delete_profile(project_id, &profile_id).await {
        Ok(_) => {
            let _ = control
                .audit(
                    Some(project_id),
                    auth.key_id.as_deref().unwrap_or("unknown"),
                    "profile.deleted",
                    Some(&profile_id),
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => render_error(e, &request_id),
    }
}

async fn schedule_service(state: &AppState) -> RenderResult<ScheduleService> {
    state.schedules.read().await.clone().ok_or_else(|| {
        RenderError::new(
            "schedules_disabled",
            "Schedules are disabled for this ViperCapture instance.",
            503,
            false,
        )
    })
}
async fn require_resource_access(
    state: &AppState,
    kind: &str,
    resource_id: &str,
    auth: &AuthContext,
) -> RenderResult<()> {
    if state.config.control_enabled && !auth.is_admin {
        let Some(control) = state.control.clone() else {
            return Ok(());
        };
        let Some(project) = auth.project_id.as_deref() else {
            return Err(RenderError::new(
                &format!("{kind}_not_found"),
                format!("The {kind} was not found."),
                404,
                false,
            ));
        };
        if !control.is_owner(kind, resource_id, project).await? {
            return Err(RenderError::new(
                &format!("{kind}_not_found"),
                format!("The {kind} was not found."),
                404,
                false,
            ));
        }
    }
    Ok(())
}
fn schedule_uuid(id: &str) -> RenderResult<()> {
    if uuid::Uuid::parse_str(id).is_err() {
        Err(RenderError::new(
            "invalid_request",
            "schedule_id must be a valid UUID",
            422,
            false,
        ))
    } else {
        Ok(())
    }
}
fn parse_schedule_create(
    body: &[u8],
) -> Result<(String, String, String, bool, RenderRequest), RenderError> {
    let document: Value = serde_json::from_slice(body)
        .map_err(|e| RenderError::new("invalid_request", e.to_string(), 422, false))?;
    let object = document.as_object().ok_or_else(|| {
        RenderError::new(
            "invalid_request",
            "request body must be a JSON object",
            422,
            false,
        )
    })?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "name" | "cron" | "timezone" | "enabled" | "render"
        )
    }) {
        return Err(RenderError::new(
            "invalid_request",
            "unsupported schedule field",
            422,
            false,
        ));
    }
    let name = object.get("name").and_then(Value::as_str).unwrap_or("");
    let cron = object.get("cron").and_then(Value::as_str).unwrap_or("");
    let timezone = object
        .get("timezone")
        .and_then(Value::as_str)
        .unwrap_or("UTC");
    if name.is_empty() || name.len() > 128 {
        return Err(RenderError::new(
            "invalid_request",
            "name must contain 1 to 128 characters",
            422,
            false,
        ));
    }
    if cron.is_empty() || cron.len() > 128 {
        return Err(RenderError::new(
            "invalid_request",
            "cron must contain 1 to 128 characters",
            422,
            false,
        ));
    }
    if timezone.is_empty() || timezone.len() > 64 {
        return Err(RenderError::new(
            "invalid_request",
            "timezone must contain 1 to 64 characters",
            422,
            false,
        ));
    }
    let enabled = object
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let render_value = object
        .get("render")
        .cloned()
        .ok_or_else(|| RenderError::new("invalid_request", "render is required", 422, false))?;
    let render = RenderRequest::validate_value(render_value)
        .map_err(|e| RenderError::new("invalid_request", e.0, 422, false))?;
    crate::schedules::validate_cron(cron, timezone)?;
    Ok((name.into(), cron.into(), timezone.into(), enabled, render))
}
fn parse_schedule_update(
    body: &[u8],
) -> Result<
    (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<bool>,
        Option<RenderRequest>,
    ),
    RenderError,
> {
    let document: Value = serde_json::from_slice(body)
        .map_err(|e| RenderError::new("invalid_request", e.to_string(), 422, false))?;
    let object = document.as_object().ok_or_else(|| {
        RenderError::new(
            "invalid_request",
            "request body must be a JSON object",
            422,
            false,
        )
    })?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "name" | "cron" | "timezone" | "enabled" | "render"
        )
    }) {
        return Err(RenderError::new(
            "invalid_request",
            "unsupported schedule field",
            422,
            false,
        ));
    }
    fn text(
        object: &serde_json::Map<String, Value>,
        key: &str,
        max: usize,
    ) -> Result<Option<String>, RenderError> {
        if !object.contains_key(key) || object.get(key).is_some_and(Value::is_null) {
            return Ok(None);
        }
        let Some(value) = object.get(key).and_then(Value::as_str) else {
            return Err(RenderError::new(
                "invalid_request",
                format!("{key} must be a string"),
                422,
                false,
            ));
        };
        if value.is_empty() || value.len() > max {
            return Err(RenderError::new(
                "invalid_request",
                format!("{key} must contain 1 to {max} characters"),
                422,
                false,
            ));
        }
        Ok(Some(value.into()))
    }
    let enabled = if object.contains_key("enabled") && !object["enabled"].is_null() {
        Some(object["enabled"].as_bool().ok_or_else(|| {
            RenderError::new("invalid_request", "enabled must be a boolean", 422, false)
        })?)
    } else {
        None
    };
    let render = if object.contains_key("render") && !object["render"].is_null() {
        Some(
            RenderRequest::validate_value(object["render"].clone())
                .map_err(|e| RenderError::new("invalid_request", e.0, 422, false))?,
        )
    } else {
        None
    };
    Ok((
        text(object, "name", 128)?,
        text(object, "cron", 128)?,
        text(object, "timezone", 64)?,
        enabled,
        render,
    ))
}

async fn create_schedule(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    body: Bytes,
) -> Response {
    let service = match schedule_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let (name, cron, timezone, enabled, render) = match parse_schedule_create(&body) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    if let Err(error) = validate_profile_access(&state, &render, &auth).await {
        return render_error(error, &request_id);
    }
    if let Err(error) = validate_job_delivery(&state, &render).await {
        return render_error(error, &request_id);
    }
    let schedule_id = uuid::Uuid::new_v4().to_string();
    let payload_size = service.payload_size(&schedule_id, &render) as i64;
    if let (Some(control), Some(project)) = (state.control.clone(), auth.project_id.as_deref()) {
        if let Err(error) = control
            .reserve_schedule(&schedule_id, project, payload_size)
            .await
        {
            return render_error(error, &request_id);
        }
    }
    match service
        .create_schedule(
            &name,
            &cron,
            &timezone,
            enabled,
            &render,
            Some(schedule_id.clone()),
            auth.project_id.clone(),
        )
        .await
    {
        Ok(record) => {
            let mut r =
                (StatusCode::CREATED, Json(public_schedule_document(&record))).into_response();
            r.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&format!("/v1/schedules/{}", record.id)).unwrap(),
            );
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(error) => {
            if let (Some(control), Some(project)) =
                (state.control.clone(), auth.project_id.as_deref())
            {
                let _ = control
                    .disown("schedule", &schedule_id, Some(project))
                    .await;
            }
            render_error(error, &request_id)
        }
    }
}
async fn list_schedules(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let service = match schedule_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 100);
    let project = if state.config.control_enabled && !auth.is_admin {
        auth.project_id.as_deref()
    } else {
        None
    };
    match service
        .list(limit + 1, query.get("after").map(String::as_str), project)
        .await
    {
        Ok(mut records) => {
            let has_more = records.len() > limit;
            records.truncate(limit);
            let next = if has_more {
                records.last().map(schedule_cursor)
            } else {
                None
            };
            let items: Vec<Value> = records.iter().map(public_schedule_document).collect();
            let mut r = Json(json!({"count":items.len(),"schedules":items,"next_cursor":next}))
                .into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn read_schedule(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(schedule_id): axum::extract::Path<String>,
) -> Response {
    if let Err(e) = schedule_uuid(&schedule_id) {
        return render_error(e, &request_id);
    }
    if let Err(e) = require_resource_access(&state, "schedule", &schedule_id, &auth).await {
        return render_error(e, &request_id);
    }
    let service = match schedule_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match service.get(&schedule_id).await {
        Ok(Some(record)) => {
            let mut r = Json(public_schedule_document(&record)).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Ok(None) => render_error(
            RenderError::new(
                "schedule_not_found",
                "The schedule was not found.",
                404,
                false,
            ),
            &request_id,
        ),
        Err(e) => render_error(e, &request_id),
    }
}
async fn update_schedule(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(schedule_id): axum::extract::Path<String>,
    body: Bytes,
) -> Response {
    if let Err(e) = schedule_uuid(&schedule_id) {
        return render_error(e, &request_id);
    }
    if let Err(e) = require_resource_access(&state, "schedule", &schedule_id, &auth).await {
        return render_error(e, &request_id);
    }
    let service = match schedule_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let record = match service.get(&schedule_id).await {
        Ok(Some(v)) => v,
        Ok(None) => {
            return render_error(
                RenderError::new(
                    "schedule_not_found",
                    "The schedule was not found.",
                    404,
                    false,
                ),
                &request_id,
            );
        }
        Err(e) => return render_error(e, &request_id),
    };
    let (name, cron, timezone, enabled, render) = match parse_schedule_update(&body) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    if let Some(render) = &render {
        if let Err(error) = validate_profile_access(&state, render, &auth).await {
            return render_error(error, &request_id);
        }
        if let Err(error) = validate_job_delivery(&state, render).await {
            return render_error(error, &request_id);
        }
        if let (Some(control), Some(project)) = (
            state.control.clone(),
            record.project_id.as_deref().or(auth.project_id.as_deref()),
        ) {
            let size = service.payload_size(&schedule_id, render) as i64;
            if let Err(error) = control.resize_schedule(&schedule_id, project, size).await {
                return render_error(error, &request_id);
            }
        }
    }
    match service
        .update(&record, name, cron, timezone, enabled, render)
        .await
    {
        Ok(record) => {
            let mut r = Json(public_schedule_document(&record)).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn delete_schedule(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(schedule_id): axum::extract::Path<String>,
) -> Response {
    if let Err(e) = schedule_uuid(&schedule_id) {
        return render_error(e, &request_id);
    }
    if let Err(e) = require_resource_access(&state, "schedule", &schedule_id, &auth).await {
        return render_error(e, &request_id);
    }
    let service = match schedule_service(&state).await {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let owner = if let Some(control) = state.control.clone() {
        match control.owner("schedule", &schedule_id).await {
            Ok(v) => v,
            Err(e) => return render_error(e, &request_id),
        }
    } else {
        None
    };
    match service.delete(&schedule_id).await {
        Ok(true) => {
            if let (Some(control), Some(owner)) = (state.control.clone(), owner) {
                let _ = control.disown("schedule", &schedule_id, Some(&owner)).await;
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => render_error(
            RenderError::new(
                "schedule_not_found",
                "The schedule was not found.",
                404,
                false,
            ),
            &request_id,
        ),
        Err(e) => render_error(e, &request_id),
    }
}

fn control_unavailable() -> RenderError {
    RenderError::new(
        "control_plane_disabled",
        "Set VIPERCAPTURE_ADMIN_TOKEN to enable the control plane.",
        503,
        false,
    )
}
fn require_admin(state: &AppState, auth: &AuthContext) -> RenderResult<Arc<ControlPlane>> {
    // Python checks the control plane first and answers 401, not 403: the
    // caller's credentials are missing or wrong, never merely insufficient.
    if state.control.is_none() {
        return Err(control_unavailable());
    }
    if !auth.is_admin {
        return Err(RenderError::new(
            "admin_unauthorized",
            "A valid administrator token is required.",
            401,
            false,
        ));
    }
    state.control.clone().ok_or_else(control_unavailable)
}
fn parse_project_create(body: &[u8]) -> Result<(String, i64, i64), RenderError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| RenderError::new("invalid_request", e.to_string(), 422, false))?;
    let object = value.as_object().ok_or_else(|| {
        RenderError::new(
            "invalid_request",
            "request body must be a JSON object",
            422,
            false,
        )
    })?;
    if object
        .keys()
        .any(|k| !matches!(k.as_str(), "name" | "requests_per_minute" | "concurrency"))
    {
        return Err(RenderError::new(
            "invalid_request",
            "unsupported project field",
            422,
            false,
        ));
    }
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name.is_empty() || name.len() > 128 {
        return Err(RenderError::new(
            "invalid_request",
            "name must contain 1 to 128 characters",
            422,
            false,
        ));
    }
    let rpm = object
        .get("requests_per_minute")
        .and_then(Value::as_i64)
        .unwrap_or(60);
    let concurrency = object
        .get("concurrency")
        .and_then(Value::as_i64)
        .unwrap_or(2);
    if !(1..=100_000).contains(&rpm) || !(1..=1_000).contains(&concurrency) {
        return Err(RenderError::new(
            "invalid_request",
            "project limits are outside the supported range",
            422,
            false,
        ));
    }
    Ok((name.into(), rpm, concurrency))
}
fn parse_key_create(body: &[u8]) -> Result<(String, Vec<String>), RenderError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|e| RenderError::new("invalid_request", e.to_string(), 422, false))?;
    let object = value.as_object().ok_or_else(|| {
        RenderError::new(
            "invalid_request",
            "request body must be a JSON object",
            422,
            false,
        )
    })?;
    if object
        .keys()
        .any(|k| !matches!(k.as_str(), "name" | "scopes"))
    {
        return Err(RenderError::new(
            "invalid_request",
            "unsupported API key field",
            422,
            false,
        ));
    }
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("default");
    if name.is_empty() || name.len() > 128 {
        return Err(RenderError::new(
            "invalid_request",
            "name must contain 1 to 128 characters",
            422,
            false,
        ));
    }
    let scopes = if let Some(value) = object.get("scopes") {
        let Some(items) = value.as_array() else {
            return Err(RenderError::new(
                "invalid_request",
                "scopes must be an array",
                422,
                false,
            ));
        };
        let mut scopes = Vec::new();
        for item in items {
            let Some(scope) = item.as_str() else {
                return Err(RenderError::new(
                    "invalid_request",
                    "scopes must be strings",
                    422,
                    false,
                ));
            };
            if !matches!(
                scope,
                "render" | "jobs" | "schedules" | "profiles" | "baselines"
            ) {
                return Err(RenderError::new(
                    "invalid_request",
                    "scopes contain an unsupported value",
                    422,
                    false,
                ));
            };
            scopes.push(scope.into());
        }
        if scopes.is_empty() {
            return Err(RenderError::new(
                "invalid_request",
                "at least one scope is required",
                422,
                false,
            ));
        }
        scopes
    } else {
        vec![
            "render".into(),
            "jobs".into(),
            "schedules".into(),
            "profiles".into(),
            "baselines".into(),
        ]
    };
    Ok((name.into(), scopes))
}

async fn create_project(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    body: Bytes,
) -> Response {
    let control = match require_admin(&state, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let (name, rpm, concurrency) = match parse_project_create(&body) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match control.create_project(&name, rpm, concurrency).await {
        Ok(document) => {
            let _ = control
                .audit(
                    Some(document["id"].as_str().unwrap_or_default()),
                    "admin",
                    "project.created",
                    document["id"].as_str(),
                )
                .await;
            let mut r = (StatusCode::CREATED, Json(document)).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn list_projects(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
) -> Response {
    let control = match require_admin(&state, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match control.list_projects().await {
        Ok(projects) => {
            let mut r = Json(projects).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn create_api_key(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(project_id): axum::extract::Path<String>,
    body: Bytes,
) -> Response {
    let control = match require_admin(&state, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let (name, scopes) = match parse_key_create(&body) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match control.create_key(&project_id, &name, scopes).await {
        Ok(document) => {
            let _ = control
                .audit(
                    Some(&project_id),
                    "admin",
                    "api_key.created",
                    document["id"].as_str(),
                )
                .await;
            let mut r = (StatusCode::CREATED, Json(document)).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn revoke_api_key(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(key_id): axum::extract::Path<String>,
) -> Response {
    let control = match require_admin(&state, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match control.revoke_key(&key_id).await {
        Ok(true) => {
            let _ = control
                .audit(None, "admin", "api_key.revoked", Some(&key_id))
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => render_error(
            RenderError::new(
                "api_key_not_found",
                "The API key was not found.",
                404,
                false,
            ),
            &request_id,
        ),
        Err(e) => render_error(e, &request_id),
    }
}
async fn audit_events(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let control = match require_admin(&state, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(1, 1000);
    match control.audits(limit).await {
        Ok(events) => {
            let mut r = Json(events).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn operator_status(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
) -> Response {
    if let Err(e) = require_admin(&state, &auth) {
        return render_error(e, &request_id);
    }
    let browsers = state.browsers.read().await;
    let mut browser_status = serde_json::Map::new();
    for engine in [
        BrowserEngine::Chromium,
        BrowserEngine::Firefox,
        BrowserEngine::Webkit,
    ] {
        browser_status.insert(
            engine.as_str().into(),
            json!(
                browsers
                    .get(&engine)
                    .is_some_and(|pool| pool.iter().any(|b| b.is_connected()))
            ),
        );
    }
    let mut r=Json(json!({
        "role":state.config.process_role,
        "browser_connected":browsers.get(&BrowserEngine::Chromium).is_some_and(|pool|pool.iter().any(|b|b.is_connected())),
        "browsers":browser_status,
        "async_jobs":state.jobs.read().await.is_some(),
        "worker_count":state.config.async_workers,
        "control_plane":state.config.control_enabled,
        "custom_proxies":state.config.allow_custom_proxies,
        "captcha_handler":false,
    })).into_response();
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

async fn certified_capture_public_key(request_id: Extension<RequestId>) -> Response {
    let secret = std::env::var("VIPERCAPTURE_CERTIFICATION_SECRET").unwrap_or_default();
    if secret.len() < 32 {
        return render_error(
            RenderError::new(
                "certification_disabled",
                "Certified captures are disabled.",
                503,
                false,
            ),
            &request_id,
        );
    }
    Json(json!({"algorithm":"Ed25519","public_key":crate::render_cache::certification_public_key(&secret)})).into_response()
}

fn is_local_control_request(addr: &SocketAddr, headers: &HeaderMap) -> bool {
    let client = addr.ip().to_string();
    let host_header = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let host = if host_header.starts_with('[') {
        host_header[1..host_header.find(']').unwrap_or(1)].to_string()
    } else {
        host_header
            .split(':')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let port = host_header
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(80);
    let expected = [
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ];
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    matches!(client.as_str(), "127.0.0.1" | "::1")
        && matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1")
        && origin.is_none_or(|origin| expected.iter().any(|v| v == origin))
}
fn local_detail(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({"detail":detail}))).into_response()
}

fn presets_file(config: &ServerConfig) -> PathBuf {
    config
        .cache_directory
        .parent()
        .unwrap_or_else(|| std::path::Path::new(".vipercapture"))
        .join("presets")
        .join("presets.json")
}
fn read_presets(config: &ServerConfig) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(presets_file(config)) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter(|item| {
            item.get("name").is_some_and(Value::is_string)
                && item.get("settings").is_some_and(Value::is_object)
        })
        .collect()
}
fn write_presets(config: &ServerConfig, presets: &[Value]) -> Result<(), std::io::Error> {
    let path = presets_file(config);
    let directory = path.parent().expect("presets path has parent");
    std::fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700));
    }
    let temporary = directory.join(format!(".presets.json.{}.tmp", std::process::id()));
    std::fs::write(
        &temporary,
        serde_json::to_string_pretty(presets).unwrap_or_default(),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, path)
}

async fn list_local_presets(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !is_local_control_request(&addr, &headers) {
        return local_detail(
            StatusCode::FORBIDDEN,
            "Presets can only be managed from the local ViperCapture interface",
        );
    }
    let config = state.config.clone();
    let presets = tokio::task::spawn_blocking(move || read_presets(&config))
        .await
        .unwrap_or_default();
    Json(json!({"presets":presets})).into_response()
}
async fn save_local_preset(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !is_local_control_request(&addr, &headers) {
        return local_detail(
            StatusCode::FORBIDDEN,
            "Presets can only be managed from the local ViperCapture interface",
        );
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return local_detail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Preset payload must be a JSON object",
            );
        }
    };
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if name.is_empty() || name.chars().count() > 40 {
        return local_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Preset name must be 1-40 characters",
        );
    }
    let Some(settings) = payload
        .get("settings")
        .filter(|value| value.is_object())
        .cloned()
    else {
        return local_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Preset settings must be a small JSON object",
        );
    };
    if serde_json::to_vec(&settings)
        .map(|v| v.len())
        .unwrap_or(usize::MAX)
        > 131_072
    {
        return local_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Preset settings must be a small JSON object",
        );
    }
    let config = state.config.clone();
    let result = tokio::task::spawn_blocking(move || {
        let mut presets = read_presets(&config);
        if presets
            .iter()
            .any(|preset| preset.get("name").and_then(Value::as_str) == Some(name.as_str()))
        {
            return Err((
                StatusCode::CONFLICT,
                "A preset with that name already exists",
            ));
        }
        if presets.len() >= 12 {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Preset limit reached (12); delete one first",
            ));
        }
        presets.insert(0, json!({"name":name,"settings":settings}));
        write_presets(&config, &presets)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Preset storage failed"))?;
        Ok(presets)
    })
    .await
    .unwrap_or_else(|_| Err((StatusCode::INTERNAL_SERVER_ERROR, "Preset storage failed")));
    match result {
        Ok(presets) => (StatusCode::CREATED, Json(json!({"presets":presets}))).into_response(),
        Err((status, detail)) => local_detail(status, detail),
    }
}
async fn delete_local_preset(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    if !is_local_control_request(&addr, &headers) {
        return local_detail(
            StatusCode::FORBIDDEN,
            "Presets can only be managed from the local ViperCapture interface",
        );
    }
    let config = state.config.clone();
    let presets = tokio::task::spawn_blocking(move || {
        let presets: Vec<Value> = read_presets(&config)
            .into_iter()
            .filter(|preset| preset.get("name").and_then(Value::as_str) != Some(name.as_str()))
            .collect();
        let _ = write_presets(&config, &presets);
        presets
    })
    .await
    .unwrap_or_default();
    Json(json!({"presets":presets})).into_response()
}

async fn set_local_gpu_mode(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !is_local_control_request(&addr, &headers) {
        return local_detail(
            StatusCode::FORBIDDEN,
            "GPU mode can only be changed from the local ViperCapture interface",
        );
    }
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mode = payload
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !matches!(mode, "off" | "auto") {
        return local_detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "GPU mode must be off or auto",
        );
    }
    if state.gpu_mode.read().await.as_str() == mode {
        return Json(json!({"gpu":{"mode":mode,"hardware_active":state.gpu_hardware_active.load(Ordering::SeqCst),"mutable":true}})).into_response();
    }
    if !state.chromium_ready().await {
        return render_error(
            RenderError::new(
                "browser_unavailable",
                "The chromium browser is not installed or could not start.",
                503,
                false,
            ),
            &Extension(RequestId("req_local".into())),
        );
    }
    let mut replacement_config = (*state.config).clone();
    replacement_config.gpu_mode = mode.to_string();
    let target = state.config.browser_pool_size.max(1);
    let mut replacements = Vec::new();
    for _ in 0..target {
        match tokio::time::timeout(
            Duration::from_secs(15),
            launch_browser(
                state.playwright.as_ref(),
                &replacement_config,
                BrowserEngine::Chromium,
            ),
        )
        .await
        {
            Ok(Ok(browser)) => replacements.push(browser),
            _ => {
                for browser in replacements {
                    browser.close().await.ok();
                }
                return render_error(
                    RenderError::new(
                        "browser_unavailable",
                        "The chromium browser is not installed or could not start.",
                        503,
                        false,
                    ),
                    &Extension(RequestId("req_local".into())),
                );
            }
        }
    }
    let hardware = hardware_gpu_active(&replacements[0]).await;
    let previous = {
        let mut pools = state.browsers.write().await;
        pools
            .insert(BrowserEngine::Chromium, replacements)
            .unwrap_or_default()
    };
    *state.gpu_mode.write().await = mode.to_string();
    state.gpu_hardware_active.store(hardware, Ordering::SeqCst);
    tokio::spawn(async move {
        for browser in previous {
            browser.close().await.ok();
        }
    });
    Json(json!({"gpu":{"mode":mode,"hardware_active":hardware,"mutable":true}})).into_response()
}

async fn create_signed_url(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    if state.config.signing_secret.is_empty() {
        return render_error(
            RenderError::new(
                "signed_urls_disabled",
                "Signed render URLs are disabled for this ViperCapture instance.",
                503,
                false,
            ),
            &request_id,
        );
    }
    let expected = if state.config.signing_admin_token.is_empty() {
        &state.config.signing_secret
    } else {
        &state.config.signing_admin_token
    };
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let token = supplied.strip_prefix("Bearer ").unwrap_or_default();
    if token.len() != expected.len() || !constant_time_eq(token.as_bytes(), expected.as_bytes()) {
        return render_error(
            RenderError::new(
                "signing_unauthorized",
                "A valid signing administrator token is required.",
                401,
                false,
            ),
            &request_id,
        );
    }
    let payload = match RenderRequest::parse_json(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return render_error(
                RenderError::new("invalid_request", error.0, 422, false),
                &request_id,
            );
        }
    };
    if payload.delivery.webhook_url.is_some() {
        return render_error(
            RenderError::new(
                "delivery_requires_async_job",
                "Webhook delivery is accepted only by POST /v1/jobs.",
                422,
                false,
            ),
            &request_id,
        );
    }
    if payload.profile_id.is_some() {
        return render_error(
            RenderError::new(
                "signed_profile_unsupported",
                "Signed render URLs cannot use persistent browser profiles.",
                422,
                false,
            ),
            &request_id,
        );
    }
    let ttl = query
        .get("ttl_seconds")
        .map(|v| v.parse::<u64>())
        .transpose()
        .ok()
        .flatten()
        .unwrap_or(3600);
    let (encoded, expires, signature) = match crate::signed_urls::sign_render_request(
        &payload,
        &state.config.signing_secret,
        ttl,
        None,
    ) {
        Ok(value) => value,
        Err(message) => {
            return render_error(
                RenderError::new("signed_url_invalid", message, 422, false),
                &request_id,
            );
        }
    };
    let path = format!(
        "/v1/render/signed?payload={}&expires={}&signature={}",
        urlencoding(&encoded),
        expires,
        signature
    );
    let url = if state.config.public_url.is_empty() {
        path
    } else {
        format!("{}{}", state.config.public_url, path)
    };
    let mut response = (StatusCode::OK, Json(json!({"url":url,"expires":expires}))).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn render_signed(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if state.config.signing_secret.is_empty() {
        return render_error(
            RenderError::new(
                "signed_urls_disabled",
                "Signed render URLs are disabled for this ViperCapture instance.",
                503,
                false,
            ),
            &request_id,
        );
    }
    let (Some(payload), Some(expires_text), Some(signature)) = (
        query.get("payload"),
        query.get("expires"),
        query.get("signature"),
    ) else {
        return render_error(
            RenderError::new(
                "signed_url_invalid",
                "The signed render payload is invalid.",
                400,
                false,
            ),
            &request_id,
        );
    };
    let Ok(expires) = expires_text.parse::<u64>() else {
        return render_error(
            RenderError::new(
                "signed_url_invalid",
                "The signed render payload is invalid.",
                400,
                false,
            ),
            &request_id,
        );
    };
    let payload = match crate::signed_urls::verify_render_request(
        payload,
        expires,
        signature,
        &state.config.signing_secret,
        None,
    ) {
        Ok(payload) => payload,
        Err(error) => return render_error(error, &request_id),
    };
    if payload.profile_id.is_some() {
        return render_error(
            RenderError::new(
                "signed_profile_unsupported",
                "Signed render URLs cannot use persistent browser profiles.",
                422,
                false,
            ),
            &request_id,
        );
    }
    let output = payload.output;
    let mut response = render_payload_response(state, payload, &request_id, &auth).await;
    if output != OutputFormat::Html {
        if let Some(value) = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.replacen("attachment", "inline", 1))
            .and_then(|v| HeaderValue::from_str(&v).ok())
        {
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, value);
        }
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y
    }
    diff == 0
}
fn urlencoding(value: &str) -> String {
    percent_encoding::percent_encode(value.as_bytes(), percent_encoding::NON_ALPHANUMERIC)
        .to_string()
}

async fn visual_diff_endpoint(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    mut multipart: Multipart,
) -> Response {
    // The upload is fully collected before the diff slot is taken — a slow
    // client trickling its body must not hold the slot away from completed
    // uploads waiting to compute.
    let mut baseline: Option<Bytes> = None;
    let mut current: Option<Bytes> = None;
    let mut pixel_threshold = 0u8;
    let mut max_difference_ratio = 0.0f64;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return render_error(
                    RenderError::new(
                        "diff_options_invalid",
                        format!("Multipart input is invalid: {error}"),
                        422,
                        false,
                    ),
                    &request_id,
                );
            }
        };
        let name = field.name().unwrap_or_default().to_string();
        let bytes = match field.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => {
                return render_error(
                    RenderError::new(
                        "diff_options_invalid",
                        format!("Multipart input is invalid: {error}"),
                        422,
                        false,
                    ),
                    &request_id,
                );
            }
        };
        match name.as_str() {
            "baseline" => baseline = Some(bytes),
            "current" => current = Some(bytes),
            "pixel_threshold" => {
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    return render_error(
                        RenderError::new(
                            "diff_options_invalid",
                            "pixel_threshold must be between 0 and 255",
                            422,
                            false,
                        ),
                        &request_id,
                    );
                };
                let Ok(value) = text.parse::<u8>() else {
                    return render_error(
                        RenderError::new(
                            "diff_options_invalid",
                            "pixel_threshold must be between 0 and 255",
                            422,
                            false,
                        ),
                        &request_id,
                    );
                };
                pixel_threshold = value;
            }
            "max_difference_ratio" => {
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    return render_error(
                        RenderError::new(
                            "diff_options_invalid",
                            "max_difference_ratio must be between 0 and 1",
                            422,
                            false,
                        ),
                        &request_id,
                    );
                };
                let Ok(value) = text.parse::<f64>() else {
                    return render_error(
                        RenderError::new(
                            "diff_options_invalid",
                            "max_difference_ratio must be between 0 and 1",
                            422,
                            false,
                        ),
                        &request_id,
                    );
                };
                max_difference_ratio = value;
            }
            _ => {}
        }
    }
    let (Some(baseline), Some(current)) = (baseline, current) else {
        return render_error(
            RenderError::new(
                "diff_options_invalid",
                "baseline and current image files are required",
                422,
                false,
            ),
            &request_id,
        );
    };
    let permit = match tokio::time::timeout(
        Duration::from_secs(CAPTURE_QUEUE_TIMEOUT_SECONDS),
        state.diff_slots.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(permit)) => permit,
        _ => {
            return render_error(
                RenderError::new(
                    "diff_queue_busy",
                    "The visual diff queue is busy.",
                    503,
                    true,
                ),
                &request_id,
            );
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        crate::visual_diff::compare_images(
            &baseline,
            &current,
            pixel_threshold,
            max_difference_ratio,
        )
        .and_then(|result| {
            crate::visual_diff::create_diff_bundle(&result).map(|bundle| (result, bundle))
        })
    })
    .await;
    drop(permit);
    let (result, bundle) = match result {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => return render_error(error, &request_id),
        Err(error) => {
            return render_error(
                RenderError::internal(format!("visual diff worker failed: {error}")),
                &request_id,
            );
        }
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"visual-diff.zip\""),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        "X-ViperCapture-Diff-Passed",
        HeaderValue::from_str(if result.passed { "true" } else { "false" }).unwrap(),
    );
    headers.insert(
        "X-ViperCapture-Difference-Ratio",
        HeaderValue::from_str(&format!("{:.8}", result.ratio)).unwrap(),
    );
    (StatusCode::OK, headers, bundle).into_response()
}

fn baseline_context(
    state: &AppState,
    name: &str,
    auth: &AuthContext,
) -> Result<(Arc<ControlPlane>, String), RenderError> {
    if name == "."
        || name == ".."
        || name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(RenderError::new(
            "baseline_name_invalid",
            "Baseline names use letters, numbers, dot, dash, and underscore.",
            422,
            false,
        ));
    }
    let control = state
        .control
        .clone()
        .filter(|_| state.config.control_enabled);
    let (Some(control), Some(project_id)) = (control, auth.project_id.clone()) else {
        return Err(RenderError::new(
            "baselines_disabled",
            "Project authentication is required for baselines.",
            503,
            false,
        ));
    };
    Ok((control, project_id))
}
fn baseline_document(document: &crate::control_plane::BaselineDocument) -> Value {
    json!({"name":document.name,"sha256":document.sha256,"bytes":document.bytes,"updated_at":document.updated_at})
}

async fn put_baseline(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(name): axum::extract::Path<String>,
    mut multipart: Multipart,
) -> Response {
    let (control, project_id) = match baseline_context(&state, &name, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    let mut body: Option<Bytes> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return render_error(
                    RenderError::new(
                        "invalid_request",
                        format!("Multipart input is invalid: {e}"),
                        422,
                        false,
                    ),
                    &request_id,
                );
            }
        };
        if field.name() == Some("image") {
            match field.bytes().await {
                Ok(bytes) => body = Some(bytes),
                Err(e) => {
                    return render_error(
                        RenderError::new(
                            "invalid_request",
                            format!("Multipart input is invalid: {e}"),
                            422,
                            false,
                        ),
                        &request_id,
                    );
                }
            }
        }
    }
    let Some(body) = body else {
        return render_error(
            RenderError::new(
                "baseline_too_large",
                "The baseline image exceeds the input limit.",
                413,
                false,
            ),
            &request_id,
        );
    };
    if body.is_empty() || body.len() > crate::visual_diff::MAX_DIFF_INPUT_BYTES {
        return render_error(
            RenderError::new(
                "baseline_too_large",
                "The baseline image exceeds the input limit.",
                413,
                false,
            ),
            &request_id,
        );
    }
    let validate_body = body.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || {
        crate::visual_diff::validate_image(&validate_body, "baseline")
    })
    .await
    .unwrap_or_else(|e| Err(RenderError::internal(e.to_string())))
    {
        return render_error(error, &request_id);
    }
    match control.put_baseline(&project_id, &name, &body).await {
        Ok((document, created)) => {
            let _ = control
                .audit(
                    Some(&project_id),
                    auth.key_id.as_deref().unwrap_or("unknown"),
                    if created {
                        "baseline.created"
                    } else {
                        "baseline.updated"
                    },
                    Some(&name),
                )
                .await;
            let mut r = (
                if created {
                    StatusCode::CREATED
                } else {
                    StatusCode::OK
                },
                Json(baseline_document(&document)),
            )
                .into_response();
            r.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&format!("/v1/baselines/{name}")).unwrap(),
            );
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn list_baselines(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
) -> Response {
    let (control, project_id) = match baseline_context(&state, "all", &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match control.list_baselines(&project_id).await {
        Ok(items) => {
            let documents: Vec<Value> = items.iter().map(baseline_document).collect();
            let mut r = Json(json!(documents)).into_response();
            r.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            r
        }
        Err(e) => render_error(e, &request_id),
    }
}
async fn delete_baseline(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    let (control, project_id) = match baseline_context(&state, &name, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    match control.delete_baseline(&project_id, &name).await {
        Ok(true) => {
            let _ = control
                .audit(
                    Some(&project_id),
                    auth.key_id.as_deref().unwrap_or("unknown"),
                    "baseline.deleted",
                    Some(&name),
                )
                .await;
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => render_error(
            RenderError::new(
                "baseline_not_found",
                "The baseline was not found.",
                404,
                false,
            ),
            &request_id,
        ),
        Err(e) => render_error(e, &request_id),
    }
}
async fn compare_baseline(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
    axum::extract::Path(name): axum::extract::Path<String>,
    mut multipart: Multipart,
) -> Response {
    let (control, project_id) = match baseline_context(&state, &name, &auth) {
        Ok(v) => v,
        Err(e) => return render_error(e, &request_id),
    };
    // Collected before the diff slot is taken — see visual_diff_endpoint.
    let mut current: Option<Bytes> = None;
    let mut pixel_threshold = 0u8;
    let mut max_difference_ratio = 0.0f64;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(_) => {
                return render_error(
                    RenderError::new(
                        "diff_options_invalid",
                        "Multipart input is invalid.",
                        422,
                        false,
                    ),
                    &request_id,
                );
            }
        };
        let field_name = field.name().unwrap_or_default().to_string();
        let bytes = match field.bytes().await {
            Ok(b) => b,
            Err(_) => {
                return render_error(
                    RenderError::new(
                        "diff_options_invalid",
                        "Multipart input is invalid.",
                        422,
                        false,
                    ),
                    &request_id,
                );
            }
        };
        match field_name.as_str() {
            "current" => current = Some(bytes),
            "pixel_threshold" => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    pixel_threshold = text.parse().unwrap_or(0);
                }
            }
            "max_difference_ratio" => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    max_difference_ratio = text.parse().unwrap_or(0.0);
                }
            }
            _ => {}
        }
    }
    let Some(current) = current else {
        return render_error(
            RenderError::new(
                "diff_options_invalid",
                "current image file is required",
                422,
                false,
            ),
            &request_id,
        );
    };
    let baseline = match control.get_baseline(&project_id, &name).await {
        Ok(Some(b)) => b,
        Ok(None) => {
            return render_error(
                RenderError::new(
                    "baseline_not_found",
                    "The baseline was not found.",
                    404,
                    false,
                ),
                &request_id,
            );
        }
        Err(e) => {
            return render_error(e, &request_id);
        }
    };
    let permit = match tokio::time::timeout(
        Duration::from_secs(CAPTURE_QUEUE_TIMEOUT_SECONDS),
        state.diff_slots.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(permit)) => permit,
        _ => {
            return render_error(
                RenderError::new(
                    "diff_queue_busy",
                    "The visual diff queue is busy.",
                    503,
                    true,
                ),
                &request_id,
            );
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        crate::visual_diff::compare_images(
            &baseline,
            &current,
            pixel_threshold,
            max_difference_ratio,
        )
        .and_then(|result| {
            crate::visual_diff::create_diff_bundle(&result).map(|bundle| (result, bundle))
        })
    })
    .await;
    drop(permit);
    let (result, bundle) = match result {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => return render_error(error, &request_id),
        Err(error) => {
            return render_error(
                RenderError::internal(format!("visual diff worker failed: {error}")),
                &request_id,
            );
        }
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    headers.insert(
        "X-ViperCapture-Diff-Passed",
        HeaderValue::from_str(if result.passed { "true" } else { "false" }).unwrap(),
    );
    headers.insert(
        "X-ViperCapture-Difference-Ratio",
        HeaderValue::from_str(&format!("{:.8}", result.ratio)).unwrap(),
    );
    (StatusCode::OK, headers, bundle).into_response()
}

async fn metrics_endpoint(
    State(state): State<AppState>,
    request_id: Extension<RequestId>,
    auth: Extension<AuthContext>,
) -> Response {
    if state.config.control_enabled && !state.config.metrics_public && !auth.is_admin {
        return render_error(
            RenderError::new(
                "admin_unauthorized",
                "A valid administrator token is required for metrics.",
                401,
                false,
            ),
            &request_id,
        );
    }
    state
        .metrics
        .gauge("capture_capacity", state.config.max_concurrency as f64, &[])
        .await;
    let workers = state.config.async_workers as f64;
    state.metrics.gauge("worker_count", workers, &[]).await;
    let body = state.metrics.prometheus().await;
    let mut r = body.into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4"),
    );
    r
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/__vipercapture__/identity", get(identity))
        .route(
            "/__vipercapture__/shutdown",
            axum::routing::post(shutdown_endpoint),
        )
        .route("/openapi.json", get(openapi))
        .route("/app-config", get(app_config))
        .route("/v1/render", post(render_v1))
        .route(
            "/v1/diff",
            post(visual_diff_endpoint).layer(DefaultBodyLimit::max(44 * 1024 * 1024)),
        )
        .route("/metrics", get(metrics_endpoint))
        .route("/v1/baselines", get(list_baselines))
        .route(
            "/v1/baselines/{name}",
            axum::routing::put(put_baseline)
                .delete(delete_baseline)
                .layer(DefaultBodyLimit::max(23 * 1024 * 1024)),
        )
        .route(
            "/v1/baselines/{name}/compare",
            post(compare_baseline).layer(DefaultBodyLimit::max(44 * 1024 * 1024)),
        )
        .route("/take", get(screenshotone_compatible))
        .route(
            "/compat/urlbox/v1/render/sync",
            post(urlbox_compatible_sync),
        )
        .route("/v1/signed-url", post(create_signed_url))
        .route("/v1/render/signed", get(render_signed))
        .route("/v1/jobs", post(create_render_job).get(list_render_jobs))
        .route("/v1/jobs/bulk", post(create_bulk_render_jobs))
        .route(
            "/v1/certification/public-key",
            get(certified_capture_public_key),
        )
        .route("/v1/schedules", post(create_schedule).get(list_schedules))
        .route(
            "/v1/schedules/{schedule_id}",
            get(read_schedule)
                .patch(update_schedule)
                .delete(delete_schedule),
        )
        .route("/v1/profiles", post(create_profile))
        .route("/v1/profiles/import", post(import_profile))
        .route("/v1/profiles/{profile_id}", delete(delete_profile))
        .route(
            "/v1/admin/projects",
            post(create_project).get(list_projects),
        )
        .route("/v1/admin/projects/{project_id}/keys", post(create_api_key))
        .route("/v1/admin/keys/{key_id}", delete(revoke_api_key))
        .route("/v1/admin/audit", get(audit_events))
        .route("/v1/admin/status", get(operator_status))
        .route(
            "/compat/urlbox/v1/render/async",
            post(urlbox_compatible_async),
        )
        .route(
            "/v1/jobs/{job_id}",
            get(read_render_job).delete(cancel_render_job),
        )
        .route("/v1/jobs/{job_id}/logs", get(read_render_job_logs))
        .route("/v1/jobs/{job_id}/result", get(read_render_job_result))
        .route(
            "/local/presets",
            get(list_local_presets).post(save_local_preset),
        )
        .route("/local/presets/{*name}", delete(delete_local_preset))
        .route("/local/gpu-mode", post(set_local_gpu_mode))
        .route("/", get(index))
        .route("/static/{*path}", get(static_asset))
        .fallback(not_found_fallback)
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            http_metrics_middleware,
        ))
        .layer(middleware::from_fn(request_id_middleware))
        .layer(middleware::from_fn(security_headers_middleware))
        .with_state(state)
}

static SHUTDOWN_TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

async fn shutdown_endpoint(headers: axum::http::HeaderMap) -> axum::response::Response {
    let expected = SHUTDOWN_TOKEN
        .get()
        .cloned()
        .or_else(|| std::env::var("VIPERCAPTURE_SHUTDOWN_TOKEN").ok())
        .unwrap_or_default();
    let supplied = headers
        .get("x-vipercapture-shutdown-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if expected.is_empty() || !constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
        return (axum::http::StatusCode::NOT_FOUND, "Not found").into_response();
    }
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        #[cfg(unix)]
        unsafe {
            libc::raise(libc::SIGINT);
        }
        #[cfg(not(unix))]
        std::process::exit(0);
    });
    Json(json!({"stopping":true,"pid":std::process::id()})).into_response()
}

pub async fn serve(config: ServerConfig) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Generate the graceful-shutdown token unless the operator supplied one,
    // and persist it with this server's address for `vipercapture kill`.
    let token = std::env::var("VIPERCAPTURE_SHUTDOWN_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let _ = SHUTDOWN_TOKEN.set(token.clone());
    let bind = format!("{}:{}", config.host, config.port);
    let (host, port) = (config.host.clone(), config.port);
    // Bind before warming browsers so a busy port fails fast.
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .map_err(|e| format!("could not listen on {bind}: {e}"))?;
    let state = create_state(config).await?;
    let app = router(state);
    crate::launcher::record_server(&host, port, &token);
    tracing::info!("ViperCapture listening on http://{bind}");
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut stop_wait = stop_rx.clone();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = stop_wait.wait_for(|stop| *stop).await;
    });
    let signal = async move {
        shutdown_signal().await;
        tracing::info!("ViperCapture shutting down");
        let _ = stop_tx.send(true);
        // Open keep-alive connections get a moment to finish, then the
        // process stops regardless so `kill` and Ctrl+C always take effect.
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    let outcome = tokio::select! {
        outcome = server => outcome.map_err(|e| e.into()),
        _ = signal => Ok(()),
    };
    crate::launcher::clear_server_record();
    outcome
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub async fn serve_on(
    addr: SocketAddr,
    config: ServerConfig,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = config;
    config.host = addr.ip().to_string();
    config.port = addr.port();
    serve(config).await
}

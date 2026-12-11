use crate::content::{self, input_document};
use crate::contract::*;
use crate::error::{RenderError, RenderResult};
use crate::image_utils;
use crate::js_metadata::METADATA_SCRIPT;
use crate::js_shadow::{SHADOW_SERIALIZE_SCRIPT, SHADOW_SIZE_SCRIPT};
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use fnmatch_regex::glob_to_regex;
use playwright_rs::protocol::{
    self, Browser, BrowserContext, BrowserContextOptions, Cookie as PwCookie,
    Geolocation as PwGeolocation, GotoOptions, Page, ProxySettings, RecordVideo, ScreenshotClip,
    ScreenshotOptions, ScreenshotType, StorageState, Viewport as PwViewport,
};
use serde_json::{Value, json};
use std::io::{Cursor, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use zip::write::SimpleFileOptions;

pub const MAX_METADATA_ITEMS: usize = 100;
pub const MAX_METADATA_VALUE_CHARS: usize = 2_048;
pub const MAX_DIAGNOSTIC_EVENTS: usize = 500;
pub const MAX_PRINT_PAGES: usize = 50;
pub const MAX_SINGLE_PAGE_WIDTH: u32 = 20_000;
pub const MAX_SINGLE_PAGE_HEIGHT: u32 = 20_000;
pub const MAX_MARKDOWN_HTML_BYTES: usize = 5 * 1024 * 1024;

pub const STABILIZE_ANIMATIONS_SCRIPT: &str = r#"() => {
    for (const animation of document.getAnimations()) {
        try {
            const timing = animation.effect?.getComputedTiming();
            if (timing && Number.isFinite(timing.endTime)) animation.finish();
            else animation.cancel();
        } catch { animation.cancel(); }
    }
}"#;
pub const CDP_CAPTURE_PREPARE_SCRIPT: &str = r#"() => {
    const style = document.createElement("style");
    style.dataset.vipercaptureScreenshot = "true";
    style.textContent = "*, *::before, *::after { caret-color: transparent !important; }";
    document.documentElement.append(style);
    void document.documentElement.offsetWidth;
}"#;
pub const CDP_CAPTURE_CLEANUP_SCRIPT: &str = r#"() => document.querySelectorAll(
    "style[data-vipercapture-screenshot]"
).forEach((style) => style.remove())"#;

const VISUAL_SETTLE_SCRIPT: &str = r#"() => new Promise((resolve) => {
    let stable = 0;
    let last = '';
    const measure = () => {
        const current = [
            document.documentElement.scrollWidth,
            document.documentElement.scrollHeight,
            document.body ? document.body.scrollWidth : 0,
            document.body ? document.body.scrollHeight : 0,
            document.images.length,
        ].join(':');
        if (current === last) stable += 1;
        else stable = 0;
        last = current;
        if (stable >= 3) resolve(true);
        else requestAnimationFrame(measure);
    };
    requestAnimationFrame(measure);
})"#;

const IMAGE_READY_SCRIPT: &str = r#"() => {
    const images = [];
    const collect = root => {
        images.push(...root.querySelectorAll('img'));
        for (const element of root.querySelectorAll('*')) {
            if (element.shadowRoot) collect(element.shadowRoot);
        }
    };
    collect(document);
    for (const image of images) image.loading = 'eager';
    return images.every(image => image.complete);
}"#;

#[derive(Debug, Clone)]
pub struct RenderLimits {
    pub output_bytes: usize,
    pub max_pixels: u64,
    pub max_full_page_height: u32,
    pub max_viewport_width: u32,
    pub max_viewport_height: u32,
    pub wait_timeout_ms: u32,
    pub delay_ms: u32,
    pub deadline_seconds: u64,
}
impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            output_bytes: 20 * 1024 * 1024,
            max_pixels: 50_000_000,
            max_full_page_height: 20_000,
            max_viewport_width: 4096,
            max_viewport_height: 4096,
            wait_timeout_ms: 15_000,
            delay_ms: 15_000,
            deadline_seconds: 90,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RenderArtifact {
    pub body: Vec<u8>,
    pub media_type: String,
    pub filename: String,
    pub metadata: Value,
}
impl RenderArtifact {
    pub fn new(body: Vec<u8>, media_type: impl Into<String>, filename: impl Into<String>) -> Self {
        Self {
            body,
            media_type: media_type.into(),
            filename: filename.into(),
            metadata: json!({}),
        }
    }
    pub fn with_metadata(mut self, metadata: Value) -> Self {
        self.metadata = metadata;
        self
    }
}

#[derive(Debug, Clone, Default)]
pub struct EngineOptions {
    pub hosted: bool,
    pub allow_scripts: bool,
    pub allow_proxies: Option<bool>,
    pub hardware_video: bool,
    /// External CAPTCHA solver command from VIPERCAPTURE_CAPTCHA_HANDLER_COMMAND.
    pub captcha_handler_command: Option<String>,
}

pub struct RenderEngine {
    pub options: EngineOptions,
}

impl Default for RenderEngine {
    fn default() -> Self {
        Self::new(EngineOptions::default())
    }
}

fn map_pw(error: playwright_rs::Error) -> RenderError {
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("timeout") || lower.contains("timed out") {
        RenderError::new(
            "target_timeout",
            "The target did not become ready in time.",
            504,
            true,
        )
    } else {
        RenderError::new(
            "render_failed",
            format!("The render failed: {text}"),
            500,
            true,
        )
    }
}

fn invalid_selector(error: &playwright_rs::Error) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("not a valid selector")
        || text.contains("unexpected token")
        || text.contains("syntax error")
}

fn timeout_error(error: &playwright_rs::Error) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("timeout") || text.contains("timed out")
}

fn wait_until(value: WaitEvent) -> protocol::WaitUntil {
    match value {
        WaitEvent::Load => protocol::WaitUntil::Load,
        WaitEvent::DomContentLoaded => protocol::WaitUntil::DomContentLoaded,
        WaitEvent::NetworkIdle => protocol::WaitUntil::NetworkIdle,
    }
}

fn wait_state(value: WaitSelectorState) -> protocol::WaitForState {
    match value {
        WaitSelectorState::Visible => protocol::WaitForState::Visible,
        WaitSelectorState::Attached => protocol::WaitForState::Attached,
        WaitSelectorState::Hidden => protocol::WaitForState::Hidden,
        WaitSelectorState::Detached => protocol::WaitForState::Detached,
    }
}

fn screenshot_type(format: OutputFormat) -> ScreenshotType {
    match format {
        OutputFormat::Jpeg => ScreenshotType::Jpeg,
        OutputFormat::Webp => ScreenshotType::Webp,
        _ => ScreenshotType::Png,
    }
}

fn extension(format: OutputFormat) -> &'static str {
    match format {
        OutputFormat::Png => "png",
        OutputFormat::Jpeg => "jpg",
        OutputFormat::Webp => "webp",
        OutputFormat::Avif => "avif",
        OutputFormat::Pdf => "pdf",
        OutputFormat::Html => "html",
        OutputFormat::Markdown => "md",
        OutputFormat::Metadata => "json",
        OutputFormat::Webm => "webm",
        OutputFormat::Mp4 => "mp4",
        OutputFormat::Gif => "gif",
    }
}

pub fn write_zip(entries: &[(String, Vec<u8>)]) -> RenderResult<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in entries {
            writer.start_file(name, options).map_err(|e| {
                RenderError::internal(format!("ZIP entry could not be started: {e}"))
            })?;
            writer.write_all(bytes).map_err(|e| {
                RenderError::internal(format!("ZIP entry could not be written: {e}"))
            })?;
        }
        writer.finish().map_err(|e| {
            RenderError::internal(format!("ZIP archive could not be finalized: {e}"))
        })?;
    }
    Ok(cursor.into_inner())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// Closes the browser context when the render future is dropped for any
/// reason — early error returns, deadline expiry, or the caller going away.
/// playwright-rs contexts have no `Drop` of their own and browsers are shared
/// and long-lived, so an unclosed context leaks a renderer process for the
/// life of the browser.
struct ContextGuard {
    context: Option<BrowserContext>,
    // Playwright finalizes recorded videos when the context closes, so the
    // recording workspace must outlive that close even when the close only
    // happens inside the spawned drop task.
    keepalive: Option<tempfile::TempDir>,
}

impl ContextGuard {
    fn new(context: &BrowserContext) -> Self {
        Self {
            context: Some(context.clone()),
            keepalive: None,
        }
    }

    fn disarm(&mut self) {
        self.context = None;
    }
}

impl Drop for ContextGuard {
    fn drop(&mut self) {
        let keepalive = self.keepalive.take();
        if let Some(context) = self.context.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _keepalive = keepalive;
                    let _ = tokio::time::timeout(Duration::from_secs(5), context.close()).await;
                });
            }
        }
    }
}

fn route_matches(url: &str, pattern: &str) -> bool {
    glob_to_regex(pattern)
        .map(|re| re.is_match(url))
        .unwrap_or(false)
}

fn device_metrics(
    device: DevicePreset,
) -> (
    Option<(u32, u32)>,
    Option<(u32, u32)>,
    Option<f64>,
    bool,
    bool,
) {
    match device {
        DevicePreset::Desktop => (None, None, None, false, false),
        DevicePreset::Iphone14 => (Some((390, 664)), Some((390, 844)), Some(3.0), true, true),
        DevicePreset::Pixel7 => (Some((412, 839)), Some((412, 915)), Some(2.625), true, true),
        DevicePreset::Ipad => (Some((810, 1080)), Some((810, 1080)), Some(2.0), true, true),
    }
}

fn device_platform(device: DevicePreset) -> Option<&'static str> {
    match device {
        DevicePreset::Desktop => None,
        DevicePreset::Iphone14 => Some("iPhone"),
        DevicePreset::Pixel7 => Some("Linux armv8l"),
        DevicePreset::Ipad => Some("iPad"),
    }
}

fn apply_device_metrics(request: &mut RenderRequest) {
    let (viewport, _, dsf, _, _) = device_metrics(request.environment.device);
    if request.environment.device != DevicePreset::Desktop {
        if let Some((w, h)) = viewport {
            // The contract parser cannot track field presence after deserialization. Defaults
            // are only replaced when they exactly match the documented desktop fallback.
            if request.viewport.width == 1280 {
                request.viewport.width = w;
            }
            if request.viewport.height == 720 {
                request.viewport.height = h;
            }
        }
        if let Some(scale) = dsf
            && request.viewport.device_scale_factor == 1.0
        {
            request.viewport.device_scale_factor = scale;
        }
    }
}

fn host_matches(hostname: &str, suffixes: &[&str]) -> bool {
    let hostname = hostname.trim_end_matches('.');
    suffixes
        .iter()
        .any(|suffix| hostname == *suffix || hostname.ends_with(&format!(".{suffix}")))
}

pub fn cleanup_category(url: &str, cleanup: &CleanupOptions) -> Option<&'static str> {
    const ADS: &[&str] = &[
        "2mdn.net",
        "adnxs.com",
        "adsrvr.org",
        "amazon-adsystem.com",
        "criteo.com",
        "criteo.net",
        "doubleclick.net",
        "googlesyndication.com",
        "googleadservices.com",
        "openx.net",
        "pubmatic.com",
        "rubiconproject.com",
        "taboola.com",
        "teads.tv",
    ];
    const TRACKERS: &[&str] = &[
        "amplitude.com",
        "clarity.ms",
        "fullstory.com",
        "google-analytics.com",
        "googletagmanager.com",
        "heapanalytics.com",
        "hotjar.com",
        "mixpanel.com",
        "mouseflow.com",
        "newrelic.com",
        "segment.io",
        "segment.com",
        "sentry.io",
    ];
    const CHATS: &[&str] = &[
        "crisp.chat",
        "drift.com",
        "driftt.com",
        "freshchat.com",
        "intercom.io",
        "intercomcdn.com",
        "livechatinc.com",
        "tawk.to",
        "userlike.com",
        "zendesk.com",
        "zopim.com",
    ];
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if cleanup.block_ads && host_matches(&host, ADS) {
        return Some("ads");
    }
    if cleanup.block_trackers && host_matches(&host, TRACKERS) {
        return Some("trackers");
    }
    if cleanup.block_chats && host_matches(&host, CHATS) {
        return Some("chats");
    }
    None
}

fn deterministic_script(timestamp_ms: u64, random_seed: u32) -> String {
    format!(
        r#"(() => {{
        const fixed = {timestamp_ms};
        const NativeDate = Date;
        function FixedDate(...args) {{
            if (new.target) return new NativeDate(...(args.length ? args : [fixed]));
            return new NativeDate(fixed).toString();
        }}
        Object.setPrototypeOf(FixedDate, NativeDate);
        FixedDate.prototype = NativeDate.prototype;
        FixedDate.now = () => fixed;
        Object.defineProperty(globalThis, 'Date', {{value: FixedDate}});
        let state = {random_seed} >>> 0;
        const nextRandom = () => ((state = (1664525 * state + 1013904223) >>> 0) / 4294967296);
        Math.random = nextRandom;
        const deterministicBytes = (array) => {{
            if (!ArrayBuffer.isView(array) || array instanceof DataView ||
                array instanceof Float32Array || array instanceof Float64Array) {{
                throw new DOMException('Expected an integer TypedArray', 'TypeMismatchError');
            }}
            if (array.byteLength > 65536) {{
                throw new DOMException('The requested length exceeds 65,536 bytes', 'QuotaExceededError');
            }}
            const bytes = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
            for (let index = 0; index < bytes.length; index += 1) {{
                bytes[index] = Math.floor(nextRandom() * 256);
            }}
            return array;
        }};
        Object.defineProperty(Crypto.prototype, 'getRandomValues', {{value: deterministicBytes}});
        Object.defineProperty(Crypto.prototype, 'randomUUID', {{value: () => {{
            const bytes = deterministicBytes(new Uint8Array(16));
            bytes[6] = (bytes[6] & 0x0f) | 0x40;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            const hex = [...bytes].map(value => value.toString(16).padStart(2, '0'));
            return `${{hex.slice(0, 4).join('')}}-${{hex.slice(4, 6).join('')}}-${{hex.slice(6, 8).join('')}}-${{hex.slice(8, 10).join('')}}-${{hex.slice(10).join('')}}`;
        }}}});
        let performanceTick = 0;
        Object.defineProperty(performance, 'timeOrigin', {{get: () => fixed}});
        Object.defineProperty(performance, 'now', {{value: () => (performanceTick += 0.1)}});
    }})()"#
    )
}

fn visual_cleanup_script(cleanup: &CleanupOptions) -> Option<String> {
    let mut selectors: Vec<&str> = Vec::new();
    if cleanup.block_ads {
        selectors.extend([
            "[id^='google_ads_']",
            "[class*=' ad-container']",
            "[class^='ad-container']",
            "[data-ad]",
            "[data-ad-slot]",
            "iframe[src*='doubleclick.net']",
        ]);
    }
    if cleanup.block_chats {
        selectors.extend([
            "#intercom-container",
            ".intercom-lightweight-app",
            "#crisp-chatbox",
            "iframe[src*='tawk.to']",
            "iframe[src*='drift.com']",
            "[class*='chat-widget']",
        ]);
    }
    if cleanup.block_newsletters {
        selectors.extend([
            "[class*='newsletter-modal']",
            "[class*='newsletter-popup']",
            "[id*='newsletter-modal']",
            "[id*='newsletter-popup']",
            "[class*='subscribe-modal']",
            "[class*='subscribe-popup']",
        ]);
    }
    if cleanup.consent_mode == ConsentMode::Hide {
        selectors.extend([
            "[class*='cookie-banner']",
            "[class*='cookie-consent']",
            "[id*='cookie-banner']",
            "[id*='cookie-consent']",
            "[class*='consent-banner']",
            "[id*='consent-banner']",
        ]);
    }
    if selectors.is_empty() {
        return None;
    }
    let selectors_json = serde_json::to_string(&selectors).ok()?;
    Some(format!(
        r#"() => {{
        for (const selector of {selectors_json}) {{
            for (const element of document.querySelectorAll(selector)) {{
                element.style.setProperty('display', 'none', 'important');
                element.setAttribute('aria-hidden', 'true');
            }}
        }}
    }}"#
    ))
}

async fn measure_page_dimensions(page: &Page) -> RenderResult<(f64, f64)> {
    let value: Value = page
        .evaluate(
            r#"() => {
        const doc = document.documentElement;
        const body = document.body;
        return {
            width: Math.max(doc.scrollWidth, body?.scrollWidth || 0),
            height: Math.max(doc.scrollHeight, body?.scrollHeight || 0)
        };
    }"#,
            None::<&()>,
        )
        .await
        .map_err(map_pw)?;
    Ok((
        value.get("width").and_then(Value::as_f64).unwrap_or(0.0),
        value.get("height").and_then(Value::as_f64).unwrap_or(0.0),
    ))
}

fn ensure_dimensions(
    width: f64,
    height: f64,
    scale: f64,
    limits: &RenderLimits,
) -> RenderResult<()> {
    let output_width = (width * scale).ceil() as u64;
    let output_height = (height * scale).ceil() as u64;
    let mut requested = [output_width, output_height];
    requested.sort_unstable();
    let mut allowed = [
        limits.max_viewport_width as u64,
        limits.max_viewport_height as u64,
    ];
    allowed.sort_unstable();
    if requested[0] > allowed[0] || requested[1] > allowed[1] {
        return Err(RenderError::new(
            "output_dimensions_exceeded",
            "The requested output dimensions exceed the account limit.",
            413,
            false,
        )
        .details(
            json!({"max_width":limits.max_viewport_width,"max_height":limits.max_viewport_height}),
        ));
    }
    let pixels = output_width * output_height;
    if pixels > limits.max_pixels {
        return Err(RenderError::new(
            "pixel_limit_exceeded",
            "The requested output exceeds the pixel limit.",
            413,
            false,
        )
        .details(json!({"max_pixels":limits.max_pixels,"pixels":pixels})));
    }
    Ok(())
}

/// Python's ensure_full_page_dimensions: the width is checked against the
/// larger of the two viewport limits rather than the sorted pair — a tall
/// page is exactly what a full-page capture is for, so its height answers to
/// max_full_page_height instead of the viewport height limit.
fn ensure_full_page(
    width: f64,
    height: f64,
    scale: f64,
    limits: &RenderLimits,
    viewport_width: f64,
) -> RenderResult<()> {
    let output_width = (width * scale).ceil() as u64;
    let output_height = (height * scale).ceil() as u64;
    if output_width > (limits.max_viewport_width as u64).max(limits.max_viewport_height as u64) {
        let mut details =
            json!({"max_width":limits.max_viewport_width,"max_height":limits.max_viewport_height});
        if width > viewport_width {
            details.as_object_mut().expect("details object").extend([
                ("page_width".into(), json!(width.ceil() as u64)),
                ("viewport_width".into(), json!(viewport_width.ceil() as u64)),
                ("suggested_action".into(), json!("preserve_viewport_width")),
            ]);
        }
        return Err(RenderError::new(
            "output_dimensions_exceeded",
            "This page is wider than your account limit.",
            413,
            false,
        )
        .details(details));
    }
    if height > limits.max_full_page_height as f64 {
        return Err(RenderError::new(
            "page_too_tall",
            "The page is too tall to capture safely.",
            413,
            false,
        )
        .details(json!({"max_full_page_height":limits.max_full_page_height})));
    }
    if output_width * output_height > limits.max_pixels {
        return Err(RenderError::new(
            "pixel_limit_exceeded",
            "The requested output exceeds the pixel limit.",
            413,
            false,
        )
        .details(json!({"max_pixels":limits.max_pixels})));
    }
    Ok(())
}

async fn load_lazy_content(
    page: &Page,
    viewport_height: u32,
    mode: LazyLoadMode,
) -> RenderResult<()> {
    if mode == LazyLoadMode::None {
        return Ok(());
    }
    let (max_steps, delay_ms, step_ratio) = match mode {
        LazyLoadMode::Adaptive => (24, 75.0, 1.0),
        LazyLoadMode::Thorough => (40, 200.0, 0.8),
        LazyLoadMode::None => unreachable!(),
    };
    let step = ((viewport_height as f64) * step_ratio).ceil().max(1.0) as u32;
    let mut position = 0u32;
    let mut stable_bottom = 0;
    page.evaluate_expression("(y => window.scrollTo({top: 0, left: 0, behavior: 'instant'}))(0)")
        .await
        .ok();
    for _ in 0..max_steps {
        let (_, height) = measure_page_dimensions(page)
            .await
            .unwrap_or((0.0, viewport_height as f64));
        let bottom = (height.ceil() as u32).saturating_sub(viewport_height);
        let mut moved = false;
        if position >= bottom {
            stable_bottom += 1;
            if stable_bottom >= 2 {
                break;
            }
        } else {
            position = (position + step).min(bottom);
            stable_bottom = 0;
            moved = true;
        }
        let arg = json!(position);
        let _: Value = page
            .evaluate(
                "(y) => window.scrollTo({top: y, left: 0, behavior: 'instant'})",
                Some(&arg),
            )
            .await
            .map_err(map_pw)?;
        if moved {
            let options = protocol::WaitForFunctionOptions::default().timeout(750.0);
            page.wait_for_function(VISUAL_SETTLE_SCRIPT, Some(options))
                .await
                .ok();
        } else {
            tokio::time::sleep(Duration::from_millis(delay_ms as u64)).await;
        }
    }
    let zero = json!(0);
    let _: Value = page
        .evaluate(
            "(y) => window.scrollTo({top: y, left: 0, behavior: 'instant'})",
            Some(&zero),
        )
        .await
        .unwrap_or(Value::Null);
    Ok(())
}

async fn wait_for_images(page: &Page, timeout_ms: u32) -> RenderResult<()> {
    let options = protocol::WaitForFunctionOptions::default().timeout(timeout_ms as f64);
    page.wait_for_function(IMAGE_READY_SCRIPT, Some(options))
        .await
        .map_err(|e| {
            if timeout_error(&e) {
                RenderError::new(
                    "wait_images_timeout",
                    "The page images did not finish loading in time.",
                    504,
                    true,
                )
            } else {
                map_pw(e)
            }
        })?;
    Ok(())
}

impl RenderEngine {
    pub fn new(options: EngineOptions) -> Self {
        Self { options }
    }

    fn allow_proxies(&self) -> bool {
        self.options.allow_proxies.unwrap_or(!self.options.hosted)
    }

    async fn run_actions(
        &self,
        page: &Page,
        request: &RenderRequest,
        limits: &RenderLimits,
    ) -> RenderResult<()> {
        for (index, action) in request.actions.iter().enumerate() {
            let timeout = action.timeout_ms.min(limits.wait_timeout_ms) as f64;
            let result: Result<(), playwright_rs::Error> = async {
                let locator = action.selector.as_ref().map(|selector| page.locator(selector.clone()).first());
                match action.action_type {
                    ActionType::Click => locator.expect("validated").click(protocol::ClickOptions::builder().timeout(timeout).build()).await?,
                    ActionType::Hover => locator.expect("validated").hover(protocol::HoverOptions::builder().timeout(timeout).build()).await?,
                    ActionType::Fill => locator.expect("validated").fill(&action.value.clone().unwrap_or_default(), protocol::FillOptions::builder().timeout(timeout).build()).await?,
                    ActionType::Press => {
                        if let Some(locator) = locator { locator.press(&action.key.clone().unwrap_or_default(), protocol::PressOptions::builder().timeout(timeout).build()).await?; }
                        else { page.keyboard().press(&action.key.clone().unwrap_or_default(), None).await?; }
                    }
                    ActionType::Select => {
                        let values: Vec<String> = action.values.clone().unwrap_or_default();
                        locator.expect("validated").select_option_multiple(&values, protocol::SelectOptions::builder().timeout(timeout).build()).await?;
                    }
                    ActionType::Scroll => {
                        if let Some(locator) = locator { locator.scroll_into_view_if_needed().await?; }
                        if action.x.is_some() || action.y.is_some() {
                            let arg = json!([action.x.unwrap_or(0.0), action.y.unwrap_or(0.0)]);
                            let _: Value = page.evaluate("([x, y]) => window.scrollBy({left: x, top: y, behavior: 'instant'})", Some(&arg)).await?;
                        }
                    }
                    ActionType::Wait => {
                        if let Some(locator) = locator { locator.wait_for(protocol::WaitForOptions::builder().state(protocol::WaitForState::Visible).timeout(timeout).build()).await?; }
                        if let Some(text) = &action.value {
                            let script = format!("() => Boolean(document.body?.innerText.includes({}))", serde_json::to_string(text).unwrap_or_default());
                            let options = protocol::WaitForFunctionOptions::default().timeout(timeout);
                            page.wait_for_function(&script, Some(options)).await?;
                        }
                        if action.delay_ms > 0 { tokio::time::sleep(Duration::from_millis(action.delay_ms.min(limits.delay_ms) as u64)).await; }
                    }
                    ActionType::Hide => {
                        locator.expect("validated").evaluate_all::<Value, ()>("elements => elements.forEach((element) => element.style.setProperty('display', 'none', 'important'))", None).await?;
                    }
                    ActionType::Javascript => {
                        if !self.options.allow_scripts {
                            return Err(playwright_rs::Error::InvalidArgument("scripts_disabled".into()));
                        }
                        page.evaluate_expression(&action.value.clone().unwrap_or_default()).await?;
                    }
                }
                if action.delay_ms > 0 && action.action_type != ActionType::Wait {
                    tokio::time::sleep(Duration::from_millis(action.delay_ms.min(limits.delay_ms) as u64)).await;
                }
                Ok(())
            }.await;
            if let Err(error) = result {
                if error.to_string() == "scripts_disabled"
                    || error.to_string().contains("scripts_disabled")
                {
                    return Err(RenderError::new(
                        "scripts_disabled",
                        "JavaScript actions are disabled by this ViperCapture instance.",
                        403,
                        false,
                    ));
                }
                if timeout_error(&error) {
                    return Err(RenderError::new(
                        "action_timeout",
                        format!("Action {index} ({}) timed out.", action.action_type),
                        504,
                        true,
                    )
                    .details(
                        json!({"action_index":index,"action_type":action.action_type.as_str()}),
                    ));
                }
                if invalid_selector(&error) {
                    return Err(RenderError::new(
                        "action_selector_invalid",
                        format!("Action {index} uses an invalid selector."),
                        422,
                        false,
                    )
                    .details(
                        json!({"action_index":index,"action_type":action.action_type.as_str()}),
                    ));
                }
                return Err(RenderError::new(
                    "action_failed",
                    format!("Action {index} ({}) failed.", action.action_type),
                    422,
                    false,
                )
                .details(json!({"action_index":index,"action_type":action.action_type.as_str()})));
            }
        }
        Ok(())
    }

    async fn wait(
        &self,
        page: &Page,
        request: &RenderRequest,
        limits: &RenderLimits,
    ) -> RenderResult<()> {
        let wait = &request.wait_for;
        let timeout = wait.timeout_ms.min(limits.wait_timeout_ms);
        if let Some(selector) = &wait.selector {
            let options = protocol::WaitForOptions::builder()
                .state(wait_state(wait.selector_state))
                .timeout(timeout as f64)
                .build();
            page.locator(selector.clone())
                .wait_for(options)
                .await
                .map_err(|e| {
                    if timeout_error(&e) {
                        RenderError::new(
                            "wait_selector_timeout",
                            format!(
                                "The wait selector did not become {} in time.",
                                wait.selector_state
                            ),
                            504,
                            true,
                        )
                    } else if invalid_selector(&e) {
                        RenderError::new(
                            "wait_selector_invalid",
                            "The wait selector is invalid.",
                            422,
                            false,
                        )
                    } else {
                        map_pw(e)
                    }
                })?;
        }
        if let Some(text) = &wait.text {
            // playwright-rs currently evaluates zero-argument wait functions only;
            // embed the already length-limited text as a JSON string literal.
            let script = format!(
                "() => Boolean(document.body?.innerText.includes({}))",
                serde_json::to_string(text).unwrap_or_default()
            );
            let options = protocol::WaitForFunctionOptions::default().timeout(timeout as f64);
            page.wait_for_function(&script, Some(options))
                .await
                .map_err(|e| {
                    if timeout_error(&e) {
                        RenderError::new(
                            "wait_text_timeout",
                            "The requested text did not become visible in time.",
                            504,
                            true,
                        )
                    } else {
                        map_pw(e)
                    }
                })?;
        }
        if wait.images {
            wait_for_images(page, timeout).await?;
        }
        if wait.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(
                wait.delay_ms.min(limits.delay_ms) as u64
            ))
            .await;
        }
        Ok(())
    }

    async fn check_assertions(
        &self,
        page: &Page,
        request: &RenderRequest,
        failed_requests: &[Value],
        matched_patterns: &mut std::collections::HashSet<String>,
    ) -> RenderResult<()> {
        for expected in &request.assertions.content_includes {
            let script = format!(
                "() => Boolean(document.documentElement?.innerText.includes({}))",
                serde_json::to_string(expected).unwrap_or_default()
            );
            let present: bool = page.evaluate(&script, None::<&()>).await.map_err(map_pw)?;
            if !present {
                return Err(RenderError::new(
                    "content_assertion_failed",
                    "Required page content was not present.",
                    424,
                    false,
                )
                .details(json!({"assertion":"content_includes","value":expected})));
            }
        }
        for forbidden in &request.assertions.content_excludes {
            let script = format!(
                "() => Boolean(document.documentElement?.innerText.includes({}))",
                serde_json::to_string(forbidden).unwrap_or_default()
            );
            let present: bool = page.evaluate(&script, None::<&()>).await.map_err(map_pw)?;
            if present {
                return Err(RenderError::new(
                    "content_assertion_failed",
                    "Forbidden page content was present.",
                    424,
                    false,
                )
                .details(json!({"assertion":"content_excludes","value":forbidden})));
            }
        }
        for pattern in &request.assertions.request_failures {
            let matched = failed_requests.iter().any(|failure| {
                failure
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|url| route_matches(url, pattern))
            });
            if matched {
                matched_patterns.insert(pattern.clone());
            }
            if !matched {
                return Err(RenderError::new(
                    "request_assertion_failed",
                    "No failed request matched the required pattern.",
                    424,
                    false,
                )
                .details(json!({"assertion":"request_failures","value":pattern})));
            }
        }
        Ok(())
    }

    async fn render_metadata(page: &Page, request: &RenderRequest) -> RenderResult<RenderArtifact> {
        let selectors: Vec<String> = request
            .elements
            .as_ref()
            .map(|items| items.iter().map(|e| e.selector.clone()).collect())
            .unwrap_or_default();
        let arg = json!({"maxItems":MAX_METADATA_ITEMS,"maxChars":MAX_METADATA_VALUE_CHARS,"elementSelectors":selectors});
        let payload: Value = page
            .evaluate(METADATA_SCRIPT, Some(&arg))
            .await
            .map_err(map_pw)?;
        if payload
            .get("elements")
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(|item| item.get("error").is_some()))
        {
            return Err(RenderError::new(
                "invalid_selector",
                "elements contains an invalid CSS selector.",
                400,
                false,
            ));
        }
        let body =
            serde_json::to_vec(&payload).map_err(|e| RenderError::internal(e.to_string()))?;
        Ok(RenderArtifact::new(
            body,
            "application/json",
            "vipercapture-metadata.json",
        ))
    }

    async fn render_mhtml(page: &Page, context: &BrowserContext) -> RenderResult<RenderArtifact> {
        let session = context.new_cdp_session(page).await.map_err(map_pw)?;
        let result = session
            .send("Page.captureSnapshot", Some(json!({"format":"mhtml"})))
            .await;
        session.detach().await.ok();
        let result = result.map_err(map_pw)?;
        let inner = result.get("result").unwrap_or(&result);
        let data = inner
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if data.is_empty() {
            return Err(RenderError::new(
                "empty_output",
                "The renderer produced an empty MHTML document.",
                502,
                true,
            ));
        }
        Ok(RenderArtifact::new(
            data.as_bytes().to_vec(),
            "multipart/related",
            "page.mhtml",
        ))
    }

    async fn render_document_output(
        page: &Page,
        request: &RenderRequest,
        limits: &RenderLimits,
    ) -> RenderResult<RenderArtifact> {
        if request.output == OutputFormat::Pdf {
            return Self::render_pdf(page, request, limits).await;
        }
        if !matches!(request.output, OutputFormat::Html | OutputFormat::Markdown) {
            return Err(RenderError::new(
                "unsupported_output",
                "The output format is not supported.",
                422,
                false,
            ));
        }
        let maximum_html_bytes = if request.output == OutputFormat::Html {
            limits.output_bytes
        } else {
            MAX_MARKDOWN_HTML_BYTES
        };
        let base_bytes: f64 = page.evaluate(r#"() => {
            const doctype = document.doctype ? new XMLSerializer().serializeToString(document.doctype) : "";
            const html = document.documentElement?.outerHTML || "";
            return new TextEncoder().encode(doctype + html).byteLength;
        }"#, None::<&()>).await.map_err(map_pw)?;
        if base_bytes as usize > maximum_html_bytes {
            return Err(RenderError::new(
                if request.output == OutputFormat::Html {
                    "output_too_large"
                } else {
                    "document_too_large"
                },
                "The hydrated document is too large to serialize.",
                413,
                false,
            )
            .details(json!({"max_bytes":maximum_html_bytes})));
        }
        let document_html: String = if request.include_shadow_dom {
            let arg = json!({"baseBytes":base_bytes as usize,"maxBytes":maximum_html_bytes});
            let estimated: f64 = page
                .evaluate(SHADOW_SIZE_SCRIPT, Some(&arg))
                .await
                .map_err(map_pw)?;
            if estimated as usize > maximum_html_bytes {
                return Err(RenderError::new(
                    if request.output == OutputFormat::Html {
                        "output_too_large"
                    } else {
                        "document_too_large"
                    },
                    "The hydrated document is too large to serialize.",
                    413,
                    false,
                )
                .details(json!({"max_bytes":maximum_html_bytes})));
            }
            page.evaluate(SHADOW_SERIALIZE_SCRIPT, None::<&()>)
                .await
                .map_err(map_pw)?
        } else {
            page.content().await.map_err(map_pw)?
        };
        if document_html.len() > maximum_html_bytes {
            return Err(RenderError::new(
                if request.output == OutputFormat::Html {
                    "output_too_large"
                } else {
                    "document_too_large"
                },
                "The hydrated document is too large to serialize.",
                413,
                false,
            )
            .details(json!({"max_bytes":maximum_html_bytes})));
        }
        let selected_html = if request.extract_mode == ExtractMode::Article {
            let (_title, article) = content::extract_article(&document_html, Some(&page.url()))?;
            article
        } else {
            document_html
        };
        if request.output == OutputFormat::Html {
            return Ok(RenderArtifact::new(
                selected_html.into_bytes(),
                "text/html; charset=utf-8",
                "vipercapture.html",
            ));
        }
        let markdown = content::html_to_markdown(&selected_html);
        Ok(RenderArtifact::new(
            markdown.into_bytes(),
            "text/markdown; charset=utf-8",
            "vipercapture.md",
        ))
    }

    async fn render_pdf(
        page: &Page,
        request: &RenderRequest,
        limits: &RenderLimits,
    ) -> RenderResult<RenderArtifact> {
        let options = request.pdf.clone().unwrap_or_default();
        let media = match request.environment.media.unwrap_or(MediaEmulation::Print) {
            MediaEmulation::Print => protocol::Media::Print,
            MediaEmulation::Screen => protocol::Media::Screen,
        };
        page.emulate_media(
            protocol::EmulateMediaOptions::builder()
                .media(media)
                .build(),
        )
        .await
        .map_err(map_pw)?;
        let dimensions: Value = page.evaluate(r#"() => ({
            width: Math.max(document.documentElement.scrollWidth, document.body?.scrollWidth || 0),
            height: Math.max(document.documentElement.scrollHeight, document.body?.scrollHeight || 0)
        })"#, None::<&()>).await.map_err(map_pw)?;
        let mut builder = protocol::PdfOptions::builder()
            .print_background(options.print_background)
            .landscape(options.orientation == Orientation::Landscape)
            .margin(protocol::PdfMargin {
                top: Some(format!("{}in", options.margins.top)),
                right: Some(format!("{}in", options.margins.right)),
                bottom: Some(format!("{}in", options.margins.bottom)),
                left: Some(format!("{}in", options.margins.left)),
            });
        if options.header_template.is_some() || options.footer_template.is_some() {
            builder = builder
                .display_header_footer(true)
                .header_template(
                    options
                        .header_template
                        .clone()
                        .unwrap_or_else(|| "<span></span>".into()),
                )
                .footer_template(
                    options
                        .footer_template
                        .clone()
                        .unwrap_or_else(|| "<span></span>".into()),
                );
        }
        let single_page = options.mode == PdfMode::SinglePage;
        if single_page {
            builder = builder.landscape(false);
            let width = dimensions
                .get("width")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .ceil()
                .max(1.0) as u32;
            let height = dimensions
                .get("height")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .ceil()
                .max(1.0) as u32;
            let sheet_width =
                width + ((options.margins.left + options.margins.right) * 96.0).ceil() as u32;
            let sheet_height =
                height + ((options.margins.top + options.margins.bottom) * 96.0).ceil() as u32;
            if sheet_width > MAX_SINGLE_PAGE_WIDTH {
                return Err(RenderError::new(
                    "pdf_page_too_wide",
                    "Single-page PDF content exceeds 20000 CSS pixels.",
                    413,
                    false,
                )
                .details(json!({"max_width":MAX_SINGLE_PAGE_WIDTH})));
            }
            if sheet_height > MAX_SINGLE_PAGE_HEIGHT {
                return Err(RenderError::new(
                    "pdf_page_too_tall",
                    "Single-page PDF content exceeds 20000 CSS pixels.",
                    413,
                    false,
                )
                .details(json!({"max_height":MAX_SINGLE_PAGE_HEIGHT})));
            }
            if sheet_width as u64 * sheet_height as u64 > limits.max_pixels {
                return Err(RenderError::new(
                    "pdf_area_limit_exceeded",
                    "Single-page PDF content exceeds the pixel area limit.",
                    413,
                    false,
                )
                .details(json!({"max_pixels":limits.max_pixels})));
            }
            builder = builder
                .width(format!("{sheet_width}px"))
                .height(format!("{sheet_height}px"))
                .page_ranges("1");
        } else {
            builder = builder.format(options.paper_size.as_str()).page_ranges(
                options
                    .page_ranges
                    .clone()
                    .unwrap_or_else(|| format!("1-{}", MAX_PRINT_PAGES + 1)),
            );
            let paper_height = if options.orientation == Orientation::Landscape {
                paper_inches(options.paper_size).0
            } else {
                paper_inches(options.paper_size).1
            };
            let printable_height =
                ((paper_height - options.margins.top - options.margins.bottom) * 96.0).max(1.0);
            let estimated_pages = (dimensions
                .get("height")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .max(1.0)
                / printable_height)
                .ceil() as usize;
            if options.page_ranges.is_none() && estimated_pages > MAX_PRINT_PAGES {
                return Err(RenderError::new(
                    "pdf_page_limit_exceeded",
                    format!("The PDF exceeds the {MAX_PRINT_PAGES}-page limit."),
                    413,
                    false,
                )
                .details(json!({"max_pages":MAX_PRINT_PAGES,"estimated_pages":estimated_pages})));
            }
        }
        let pdf = page.pdf(Some(builder.build())).await.map_err(|e| {
            if options.page_ranges.is_some()
                && e.to_string()
                    .to_ascii_lowercase()
                    .contains("page range exceeds page count")
            {
                RenderError::new(
                    "pdf_page_range_invalid",
                    "The requested PDF pages are outside the rendered document.",
                    422,
                    false,
                )
            } else {
                map_pw(e)
            }
        })?;
        let maximum = if single_page { 1 } else { MAX_PRINT_PAGES };
        let pages = content::inspect_pdf(&pdf, maximum)?;
        Ok(
            RenderArtifact::new(pdf, "application/pdf", "vipercapture.pdf")
                .with_metadata(json!({"pages":pages})),
        )
    }

    async fn multi_artifact_bundle(
        page: &Page,
        context: &BrowserContext,
        request: &RenderRequest,
        primary: RenderArtifact,
        limits: &RenderLimits,
    ) -> RenderResult<RenderArtifact> {
        let mut outputs: Vec<(String, String, RenderArtifact)> =
            vec![("primary".into(), request.output.as_str().into(), primary)];
        for output in request.side_outputs.clone().unwrap_or_default() {
            let artifact = match output {
                SideOutputFormat::Metadata => {
                    let artifact = Self::render_metadata(page, request).await?;
                    let mut document: Value = serde_json::from_slice(&artifact.body)
                        .map_err(|e| RenderError::internal(e.to_string()))?;
                    if let Some(obj) = document.as_object_mut() {
                        obj.insert("schema_version".into(), json!(1));
                        obj.insert("source_type".into(), json!(request.source_type()));
                        obj.insert("final_url".into(), json!(page.url()));
                        obj.insert(
                            "navigation_status".into(),
                            outputs[0]
                                .2
                                .metadata
                                .get("navigation_status")
                                .cloned()
                                .unwrap_or(Value::Null),
                        );
                        obj.insert(
                            "blocked_subresources".into(),
                            outputs[0]
                                .2
                                .metadata
                                .get("blocked_subresources")
                                .cloned()
                                .unwrap_or(json!(0)),
                        );
                    }
                    RenderArtifact::new(
                        serde_json::to_vec(&document).unwrap_or_default(),
                        artifact.media_type,
                        artifact.filename,
                    )
                }
                SideOutputFormat::Mhtml => Self::render_mhtml(page, context).await?,
                SideOutputFormat::Html | SideOutputFormat::Markdown => {
                    let mut side_request = request.clone();
                    side_request.output = if output == SideOutputFormat::Html {
                        OutputFormat::Html
                    } else {
                        OutputFormat::Markdown
                    };
                    Self::render_document_output(page, &side_request, limits).await?
                }
            };
            outputs.push(("side".into(), output.as_str().into(), artifact));
        }
        if let Some(thumbnails) = &request.image.thumbnails {
            let primary_image = outputs[0].2.body.clone();
            for thumbnail in thumbnails {
                let encoded = tokio::task::spawn_blocking({
                    let body = primary_image.clone();
                    let thumb = thumbnail.clone();
                    let format = request.output;
                    let quality = request.image.quality;
                    let max = limits.output_bytes;
                    let max_pixels = limits.max_pixels;
                    move || {
                        image_utils::generate_thumbnail(
                            &body, &thumb, format, quality, max, max_pixels,
                        )
                    }
                })
                .await
                .map_err(|e| RenderError::internal(e.to_string()))??;
                let artifact = RenderArtifact::new(
                    encoded.bytes,
                    encoded.content_type,
                    format!(
                        "thumbnails/{}.{}",
                        thumbnail.name,
                        extension(request.output)
                    ),
                )
                .with_metadata(json!({"width":encoded.width,"height":encoded.height}));
                outputs.push(("thumbnail".into(), thumbnail.name.clone(), artifact));
            }
        }
        let total: usize = outputs.iter().map(|(_, _, a)| a.body.len()).sum();
        if total > limits.output_bytes {
            return Err(RenderError::new(
                "output_too_large",
                "The artifact bundle exceeds the aggregate output limit.",
                413,
                false,
            ));
        }
        let mut manifest_outputs = Vec::new();
        let mut entries = Vec::new();
        for (role, name, artifact) in &outputs {
            let mut item = json!({
                "role":role,"name":name,"filename":artifact.filename,"media_type":artifact.media_type,
                "bytes":artifact.body.len(),"sha256":sha256_hex(&artifact.body)
            });
            if let (Some(w), Some(h)) = (
                artifact.metadata.get("width"),
                artifact.metadata.get("height"),
            ) {
                item["width"] = w.clone();
                item["height"] = h.clone();
            }
            manifest_outputs.push(item);
            entries.push((artifact.filename.clone(), artifact.body.clone()));
        }
        entries.push((
            "manifest.json".into(),
            serde_json::to_vec(&json!({"schema_version":1,"outputs":manifest_outputs}))
                .unwrap_or_default(),
        ));
        let body = write_zip(&entries)?;
        image_utils::enforce_bytes(body.len(), limits.output_bytes)?;
        let mut metadata = outputs[0].2.metadata.clone();
        if let Some(obj) = metadata.as_object_mut() {
            obj.insert("output_count".into(), json!(outputs.len()));
            obj.insert("outputs".into(), json!(manifest_outputs));
        }
        Ok(
            RenderArtifact::new(body, "application/zip", "vipercapture-artifacts.zip")
                .with_metadata(metadata),
        )
    }

    fn build_context_options(
        &self,
        request: &RenderRequest,
        video_dir: Option<&str>,
        profile_state: Option<&StorageState>,
        stealth_user_agent: Option<&str>,
    ) -> RenderResult<BrowserContextOptions> {
        let mut resolved = request.clone();
        apply_device_metrics(&mut resolved);
        let (desc_viewport, desc_screen, desc_dsf, is_mobile, has_touch) =
            device_metrics(request.environment.device);
        let mut builder = BrowserContextOptions::builder()
            .viewport(PwViewport {
                width: resolved.viewport.width,
                height: resolved.viewport.height,
            })
            .device_scale_factor(resolved.viewport.device_scale_factor)
            .javascript_enabled(request.network.java_script_enabled)
            .bypass_csp(request.network.bypass_csp)
            .ignore_https_errors(request.network.ignore_https_errors)
            .service_workers(
                if self.options.hosted
                    || !request.headers.is_empty()
                    || !request.network.block_url_patterns.is_empty()
                    || !request.network.block_resource_types.is_empty()
                    || request.cleanup.block_ads
                    || request.cleanup.block_trackers
                    || request.cleanup.block_chats
                {
                    "block"
                } else {
                    "allow"
                }
                .to_string(),
            );
        let screen = desc_screen
            .or(desc_viewport)
            .unwrap_or((resolved.viewport.width, resolved.viewport.height));
        builder = builder.screen(PwViewport {
            width: screen.0,
            height: screen.1,
        });
        if is_mobile {
            builder = builder.is_mobile(true);
        }
        if has_touch || request.environment.device != DevicePreset::Desktop {
            builder = builder.has_touch(true);
        }
        if let Some(color) = request.environment.color_scheme {
            builder = builder.color_scheme(color.as_str().into());
        }
        if let Some(reduced) = request.environment.reduced_motion {
            builder = builder.reduced_motion(reduced.as_str().into());
        }
        if let Some(locale) = &request.environment.locale {
            builder = builder.locale(locale.clone());
        }
        if let Some(timezone) = &request.environment.timezone {
            builder = builder.timezone_id(timezone.clone());
        }
        if let Some(agent) = &request.network.user_agent {
            builder = builder.user_agent(agent.clone());
        } else if let Some(ua) = stealth_user_agent {
            builder = builder.user_agent(ua.to_string());
        }
        if let Some(geo) = &request.network.geolocation {
            builder = builder
                .geolocation(PwGeolocation {
                    latitude: geo.latitude,
                    longitude: geo.longitude,
                    accuracy: Some(geo.accuracy),
                })
                .permissions(vec!["geolocation".into()]);
        }
        if let Some(proxy) = &request.network.proxy {
            if !self.allow_proxies() {
                return Err(RenderError::new(
                    "proxy_not_allowed",
                    "Per-request proxies are disabled by the operator.",
                    403,
                    false,
                ));
            }
            let mut settings = ProxySettings::new(&proxy.server);
            if let Some(username) = &proxy.username {
                settings = settings.username(username);
            }
            if let Some(password) = &proxy.password {
                settings = settings.password(password);
            }
            if let Some(bypass) = &proxy.bypass {
                settings = settings.bypass(bypass);
            }
            builder = builder.proxy(settings);
        }
        if let Some(dir) = video_dir {
            builder = builder.record_video(RecordVideo::new(dir).size(PwViewport {
                width: request.viewport.width,
                height: request.viewport.height,
            }));
        }
        if let Some(state) = profile_state {
            builder = builder.storage_state(state.clone());
        }
        let _ = desc_dsf;
        Ok(builder.build())
    }

    pub async fn render(
        &self,
        browser: &Browser,
        original_request: &RenderRequest,
        limits: &RenderLimits,
    ) -> RenderResult<RenderArtifact> {
        self.render_with_profile_state(browser, original_request, limits, None)
            .await
            .map(|pair| pair.0)
    }

    pub async fn render_with_profile_state(
        &self,
        browser: &Browser,
        original_request: &RenderRequest,
        limits: &RenderLimits,
        profile_state: Option<&StorageState>,
    ) -> RenderResult<(RenderArtifact, Option<StorageState>)> {
        let mut request = original_request.clone();
        apply_device_metrics(&mut request);
        let deadline = Duration::from_secs(limits.deadline_seconds);
        // The blocked-private flag and in-flight counter live out here so a
        // dropped or errored pipeline can still have its cause remapped:
        // Python turns any failure into subresource_not_public once a private
        // subresource was intercepted, because that is the real cause.
        let blocked_private = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (hosted_inflight_tx, hosted_inflight_rx) = tokio::sync::watch::channel(0usize);
        let result = tokio::time::timeout(
            deadline,
            self.render_inner(
                browser,
                &request,
                limits,
                profile_state,
                blocked_private.clone(),
                hosted_inflight_tx,
            ),
        )
        .await;
        if self.options.hosted {
            // Drain validations still in flight before reading the flag. The
            // drain is fail-closed: a cap expiry or a closed channel with a
            // non-zero count means a validation's outcome is unknown, and an
            // unproven render must not succeed. Python waits indefinitely;
            // the cap here only converts that hang into a failure, never
            // into a pass.
            let mut rx_wait = hosted_inflight_rx.clone();
            let rx = hosted_inflight_rx.clone();
            let drain_outcome =
                tokio::time::timeout(Duration::from_secs(10), rx_wait.wait_for(|n| *n == 0)).await;
            let drained = match drain_outcome {
                Ok(Ok(_)) => true,
                // A closed channel means no validation is still running —
                // unless one was dropped mid-check, which the count shows.
                Ok(Err(_)) => *rx.borrow() == 0,
                Err(_) => false,
            };
            // A flagged or unproven render is the same outcome regardless of
            // how the pipeline itself ended: the capture cannot be trusted,
            // so the network-policy error replaces success, timeout, and any
            // other failure. Pre-navigation errors can never be masked this
            // way because no validations exist to be pending or lost yet.
            let flagged = blocked_private.load(Ordering::SeqCst);
            if flagged || !drained {
                let already =
                    matches!(&result, Ok(Err(error)) if error.code == "subresource_not_public");
                if !already {
                    return Err(RenderError::new(
                        "subresource_not_public",
                        "The page attempted to load a private or non-public subresource.",
                        400,
                        false,
                    ));
                }
            }
        }
        result.map_err(|_| {
            RenderError::new(
                "render_timeout",
                "The render exceeded its total deadline.",
                504,
                true,
            )
        })?
    }

    async fn render_inner(
        &self,
        browser: &Browser,
        request: &RenderRequest,
        limits: &RenderLimits,
        profile_state: Option<&StorageState>,
        blocked_private: Arc<std::sync::atomic::AtomicBool>,
        hosted_inflight_tx: tokio::sync::watch::Sender<usize>,
    ) -> RenderResult<(RenderArtifact, Option<StorageState>)> {
        let public_urls = crate::net_policy::shared_validator();
        let target_url = request
            .url
            .clone()
            .or_else(|| request.base_url.clone())
            .unwrap_or_else(|| "about:blank".to_string());
        if self.options.hosted
            && target_url != "about:blank"
            && !public_urls.is_public(&target_url).await
        {
            return Err(RenderError::new(
                "target_not_public",
                "Private or non-public target URLs are blocked.",
                400,
                false,
            ));
        }
        ensure_dimensions(
            request.viewport.width as f64,
            request.viewport.height as f64,
            request.viewport.device_scale_factor,
            limits,
        )?;
        if request.wait_for.timeout_ms > limits.wait_timeout_ms {
            return Err(RenderError::new(
                "wait_limit_exceeded",
                "The wait timeout exceeds the plan limit.",
                413,
                false,
            ));
        }
        if request.wait_for.delay_ms > limits.delay_ms {
            return Err(RenderError::new(
                "delay_limit_exceeded",
                "The wait delay exceeds the plan limit.",
                413,
                false,
            ));
        }
        let video_temp = if matches!(
            request.output,
            OutputFormat::Webm | OutputFormat::Mp4 | OutputFormat::Gif
        ) && !request.full_page
        {
            Some(tempfile::tempdir().map_err(|e| RenderError::internal(e.to_string()))?)
        } else {
            None
        };
        let stealth_user_agent = if request.stealth
            && request.network.user_agent.is_none()
            && request.environment.device == DevicePreset::Desktop
            && matches!(request.engine, crate::contract::BrowserEngine::Chromium)
        {
            introspect_browser_user_agent(browser).await
        } else {
            None
        };
        let context_options = self.build_context_options(
            request,
            video_temp
                .as_ref()
                .map(|d| d.path().to_string_lossy().as_ref().to_owned())
                .as_deref(),
            profile_state,
            stealth_user_agent.as_deref(),
        )?;
        let context = browser
            .new_context_with_options(context_options)
            .await
            .map_err(map_pw)?;
        let mut context_guard = ContextGuard::new(&context);
        context_guard.keepalive = video_temp;
        let tracing = if request.diagnostics.bundle && request.diagnostics.include_trace {
            let tracing = context.tracing().await.ok();
            if let Some(tracing) = &tracing {
                tracing
                    .start(Some(
                        protocol::TracingStartOptions::default()
                            .screenshots(true)
                            .snapshots(true),
                    ))
                    .await
                    .ok();
            }
            tracing
        } else {
            None
        };
        if request.stealth {
            let config = crate::stealth::stealth_config(
                request.environment.locale.as_deref(),
                request.network.user_agent.as_deref(),
                &request.environment.device,
            );
            context
                .add_init_script(&crate::stealth::stealth_script(&config))
                .await
                .map_err(map_pw)?;
        }
        if request.deterministic.enabled {
            context
                .add_init_script(&deterministic_script(
                    request.deterministic.timestamp_ms,
                    request.deterministic.random_seed,
                ))
                .await
                .map_err(map_pw)?;
        }
        if let Some(platform) = device_platform(request.environment.device) {
            let script = format!(
                "Object.defineProperty(Navigator.prototype, \"platform\", {{ configurable: true, get: () => {} }})",
                serde_json::to_string(platform).unwrap_or_default()
            );
            context.add_init_script(&script).await.map_err(map_pw)?;
        }
        if !request.network.cookies.is_empty() {
            // Hosted mode confines cookies to the requested site — the same
            // cookie_domain_not_allowed check Python runs — so one tenant
            // cannot plant credentials for a domain they do not control.
            if self.options.hosted {
                let target_host = url::Url::parse(&target_url)
                    .ok()
                    .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
                    .unwrap_or_default();
                for cookie in &request.network.cookies {
                    let normalized = cookie.domain.trim_start_matches('.').to_ascii_lowercase();
                    let allowed = target_host == normalized
                        || (!normalized.is_empty()
                            && target_host.ends_with(&format!(".{normalized}")));
                    if !allowed {
                        return Err(RenderError::new(
                            "cookie_domain_not_allowed",
                            "Cookies may target only the requested site in hosted security mode.",
                            403,
                            false,
                        ));
                    }
                }
            }
            let cookies: Vec<PwCookie> = request
                .network
                .cookies
                .iter()
                .map(|cookie| {
                    let mut item = PwCookie::new(cookie.name.clone(), cookie.value.clone())
                        .domain(cookie.domain.clone())
                        .path(cookie.path.clone())
                        .http_only(cookie.http_only)
                        .secure(cookie.secure)
                        .same_site(cookie.same_site.clone());
                    if let Some(expires) = cookie.expires {
                        item = item.expires(expires);
                    }
                    item
                })
                .collect();
            context.add_cookies(&cookies).await.map_err(map_pw)?;
        }
        let blocked_subresources = Arc::new(AtomicUsize::new(0));
        let hosted_inflight_rx = hosted_inflight_tx.subscribe();
        // A hosted render fails closed the moment a private subresource is
        // known about, before whatever comes next can capture or persist it —
        // the same gate Python runs at each of its pipeline points.
        macro_rules! hosted_gate {
            () => {
                if self.options.hosted {
                    let mut rx = hosted_inflight_rx.clone();
                    let _ = rx.wait_for(|n| *n == 0).await;
                    if blocked_private.load(Ordering::SeqCst) {
                        return Err(RenderError::new(
                            "subresource_not_public",
                            "The page attempted to load a private or non-public subresource.",
                            400,
                            false,
                        ));
                    }
                }
            };
        }
        let routing_needed = self.options.hosted
            || !request.headers.is_empty()
            || !request.network.block_url_patterns.is_empty()
            || !request.network.block_resource_types.is_empty()
            || request.cleanup.block_ads
            || request.cleanup.block_trackers
            || request.cleanup.block_chats;
        if routing_needed {
            let patterns = request.network.block_url_patterns.clone();
            let resource_types: Vec<String> = request
                .network
                .block_resource_types
                .iter()
                .map(|v| v.as_str().to_string())
                .collect();
            let cleanup = request.cleanup.clone();
            let counter = blocked_subresources.clone();
            let hosted = self.options.hosted;
            let validator = public_urls.clone();
            let private_flag = blocked_private.clone();
            let inflight = hosted_inflight_tx.clone();
            let target = target_url.clone();
            let custom: Vec<(String, String)> = header_map(&request.headers).into_iter().collect();
            context
                .route("**/*", move |route| {
                    let patterns = patterns.clone();
                    let resource_types = resource_types.clone();
                    let cleanup = cleanup.clone();
                    let counter = counter.clone();
                    let validator = validator.clone();
                    let private_flag = private_flag.clone();
                    let inflight = inflight.clone();
                    let target = target.clone();
                    let custom = custom.clone();
                    async move {
                        let req = route.request();
                        let url = req.url();
                        if url.starts_with("about:")
                            || url.starts_with("blob:")
                            || url.starts_with("data:")
                        {
                            route.continue_(None).await?;
                            return Ok(());
                        }
                        if hosted {
                            inflight.send_modify(|n| *n += 1);
                            let public = validator.is_public(&url).await;
                            // The flag must be visible before the count drops:
                            // a gate that observes zero in flight must never
                            // still read a stale false.
                            if !public {
                                private_flag.store(true, Ordering::SeqCst);
                            }
                            inflight.send_modify(|n| *n -= 1);
                            if !public {
                                counter.fetch_add(1, Ordering::SeqCst);
                                route.abort(Some("blockedbyclient")).await?;
                                return Ok(());
                            }
                        }
                        let main_document = req.resource_type() == "document"
                            && req.is_navigation_request()
                            && req.frame().and_then(|f| f.parent_frame()).is_none();
                        if !main_document && resource_types.iter().any(|v| v == req.resource_type())
                        {
                            counter.fetch_add(1, Ordering::SeqCst);
                            route.abort(Some("blockedbyclient")).await?;
                            return Ok(());
                        }
                        if !main_document
                            && patterns.iter().any(|pattern| route_matches(&url, pattern))
                        {
                            counter.fetch_add(1, Ordering::SeqCst);
                            route.abort(Some("blockedbyclient")).await?;
                            return Ok(());
                        }
                        if !main_document && cleanup_category(&url, &cleanup).is_some() {
                            counter.fetch_add(1, Ordering::SeqCst);
                            route.abort(Some("blockedbyclient")).await?;
                            return Ok(());
                        }
                        if custom.is_empty() {
                            route.continue_(None).await
                        } else {
                            let browser_headers: Vec<(String, String)> =
                                req.headers().into_iter().collect();
                            let merged = crate::net_policy::routed_headers(
                                &url,
                                &target,
                                &browser_headers,
                                &custom,
                            );
                            let overrides = playwright_rs::protocol::ContinueOptions::builder()
                                .headers(merged.into_iter().collect())
                                .build();
                            route.continue_(Some(overrides)).await
                        }
                    }
                })
                .await
                .map_err(map_pw)?;
        }
        // Hosted mode closes every WebSocket: unlike routed requests their
        // frames cannot be inspected, so even a public socket is cut, matching
        // the Python network policy. Outside hosted mode sockets are closed
        // only when the websocket resource type or a URL pattern says so.
        let block_websocket_type = request
            .network
            .block_resource_types
            .iter()
            .any(|v| v.as_str() == "websocket");
        if self.options.hosted
            || block_websocket_type
            || !request.network.block_url_patterns.is_empty()
            || request.cleanup.block_ads
            || request.cleanup.block_trackers
            || request.cleanup.block_chats
        {
            let hosted = self.options.hosted;
            let validator = public_urls.clone();
            let private_flag = blocked_private.clone();
            let inflight = hosted_inflight_tx.clone();
            let counter = blocked_subresources.clone();
            let patterns = request.network.block_url_patterns.clone();
            let cleanup = request.cleanup.clone();
            context
                .route_web_socket("**", move |socket| {
                    let validator = validator.clone();
                    let private_flag = private_flag.clone();
                    let inflight = inflight.clone();
                    let counter = counter.clone();
                    let patterns = patterns.clone();
                    let cleanup = cleanup.clone();
                    async move {
                        if hosted {
                            inflight.send_modify(|n| *n += 1);
                            let public = validator.is_public(socket.url()).await;
                            if !public {
                                private_flag.store(true, Ordering::SeqCst);
                            }
                            inflight.send_modify(|n| *n -= 1);
                            if !public {
                                counter.fetch_add(1, Ordering::SeqCst);
                                socket
                                    .close(Some(
                                        playwright_rs::protocol::WebSocketRouteCloseOptions::default()
                                            .code(1008)
                                            .reason("Blocked by render network policy"),
                                    ))
                                    .await?;
                                return Ok(());
                            }
                        }
                        let blocked = hosted
                            || block_websocket_type
                            || patterns.iter().any(|pattern| route_matches(&socket.url(), pattern))
                            || cleanup_category(&socket.url(), &cleanup).is_some();
                        if blocked {
                            counter.fetch_add(1, Ordering::SeqCst);
                            socket
                                .close(Some(
                                    playwright_rs::protocol::WebSocketRouteCloseOptions::default()
                                        .code(1008)
                                        .reason("Blocked by render network policy"),
                                ))
                                .await?;
                        } else {
                            socket.connect_to_server().await?;
                        }
                        Ok(())
                    }
                })
                .await
                .map_err(map_pw)?;
        }
        let page = context.new_page().await.map_err(map_pw)?;
        if let Some(media) = request.environment.media {
            let media = match media {
                MediaEmulation::Print => protocol::Media::Print,
                MediaEmulation::Screen => protocol::Media::Screen,
            };
            page.emulate_media(
                protocol::EmulateMediaOptions::builder()
                    .media(media)
                    .build(),
            )
            .await
            .map_err(map_pw)?;
        }
        let assertion_failures = Arc::new(Mutex::new(Vec::<Value>::new()));
        if !request.assertions.request_failures.is_empty() {
            let failures = assertion_failures.clone();
            page.on_request_failed(move |failed| {
                let failures = failures.clone();
                async move {
                    let mut guard = failures.lock().await;
                    if guard.len() < 200 {
                        let url: String = failed.url().chars().take(2048).collect();
                        let error: String = failed
                            .failure()
                            .map(|f| f.to_string())
                            .unwrap_or_else(|| "request_failed".into())
                            .chars()
                            .take(512)
                            .collect();
                        guard.push(json!({"url": url, "error": error}));
                    }
                    Ok(())
                }
            })
            .await
            .ok();
            let failures = assertion_failures.clone();
            page.on_response(move |response| {
                let failures = failures.clone();
                async move {
                    let status = response.status();
                    if status >= 400 {
                        let mut guard = failures.lock().await;
                        if guard.len() < 200 {
                            let url: String = response.url().chars().take(2048).collect();
                            guard.push(json!({"url": url, "status": status}));
                        }
                    }
                    Ok(())
                }
            })
            .await
            .ok();
        }
        let network_requests = Arc::new(Mutex::new(Vec::<protocol::Request>::new()));
        if request.diagnostics.bundle {
            let requests = network_requests.clone();
            page.on_request_finished(move |finished| {
                let requests = requests.clone();
                async move {
                    let mut guard = requests.lock().await;
                    if guard.len() < crate::diagnostics::MAX_DIAGNOSTIC_EVENTS {
                        guard.push(finished);
                    }
                    Ok(())
                }
            })
            .await
            .ok();
        }
        let mut navigation_status: Option<u16> = None;
        let navigation_result = if let Some(url) = &request.url {
            page.goto(
                url,
                GotoOptions::new()
                    .wait_until(wait_until(request.wait_for.event))
                    .timeout(Duration::from_millis(
                        request.wait_for.timeout_ms.min(limits.wait_timeout_ms) as u64,
                    )),
            )
            .await
        } else {
            let document = input_document(request)?;
            if document.len() > limits.output_bytes {
                return Err(RenderError::new(
                    "document_too_large",
                    "The generated input document exceeds the output limit.",
                    413,
                    false,
                )
                .details(json!({"max_bytes":limits.output_bytes})));
            }
            page.set_content(
                &document,
                GotoOptions::new()
                    .wait_until(wait_until(request.wait_for.event))
                    .timeout(Duration::from_millis(
                        request.wait_for.timeout_ms.min(limits.wait_timeout_ms) as u64,
                    )),
            )
            .await
            .map(|_| None)
        };
        let navigation = navigation_result.map_err(|e| {
            if timeout_error(&e) {
                RenderError::new(
                    "target_timeout",
                    "The target did not become ready in time.",
                    504,
                    true,
                )
            } else {
                map_pw(e)
            }
        })?;

        if let Some(response) = navigation {
            navigation_status = Some(response.status());
        }
        hosted_gate!();
        if self.options.hosted {
            if request.url.is_some() && !public_urls.is_public(&page.url()).await {
                return Err(RenderError::new(
                    "redirect_not_public",
                    "The target redirected to a private or non-public URL.",
                    400,
                    false,
                ));
            }
        }
        if navigation_status.is_some_and(|status| request.fail_on_status.contains(&(status as u32)))
        {
            let status = navigation_status.expect("checked");
            return Err(RenderError::new(
                "target_status_failed",
                format!("The target returned configured failure status {status}."),
                424,
                status == 429 || status >= 500,
            )
            .details(json!({"target_status":status}))
            .header("X-ViperCapture-Navigation-Status", status.to_string()));
        }
        if let Some(css) = &request.custom_css {
            page.add_style_tag(
                protocol::AddStyleTagOptions::builder()
                    .content(css.clone())
                    .build(),
            )
            .await
            .map_err(|e| {
                if invalid_selector(&e) {
                    RenderError::new(
                        "custom_css_invalid",
                        "The custom CSS could not be applied.",
                        422,
                        false,
                    )
                } else {
                    map_pw(e)
                }
            })?;
        }
        self.wait(&page, &request, limits).await?;
        hosted_gate!();
        if let Some(script) = visual_cleanup_script(&request.cleanup) {
            page.evaluate_expression(&script).await.map_err(map_pw)?;
        }
        self.run_actions(&page, &request, limits).await?;
        hosted_gate!();

        if let Some(script) = visual_cleanup_script(&request.cleanup) {
            page.evaluate_expression(&script).await.map_err(map_pw)?;
        }
        crate::captcha::handle_challenge(
            &page,
            &request,
            navigation_status,
            self.options.captcha_handler_command.as_deref(),
        )
        .await?;
        hosted_gate!();
        let uses_cdp_capture = request.engine == BrowserEngine::Chromium
            && matches!(
                request.output,
                OutputFormat::Png | OutputFormat::Jpeg | OutputFormat::Webp | OutputFormat::Avif
            );
        let cdp_session = if uses_cdp_capture {
            page.evaluate_expression(CDP_CAPTURE_PREPARE_SCRIPT)
                .await
                .ok();
            Some(context.new_cdp_session(&page).await.map_err(map_pw)?)
        } else {
            None
        };
        if request.full_page && request.selector.is_none() {
            page.evaluate_expression(STABILIZE_ANIMATIONS_SCRIPT)
                .await
                .ok();
        }
        if request.full_page {
            load_lazy_content(&page, request.viewport.height, request.lazy_load).await?;
            if let Some(script) = visual_cleanup_script(&request.cleanup) {
                page.evaluate_expression(&script).await.map_err(map_pw)?;
            }
            crate::captcha::handle_challenge(
                &page,
                &request,
                navigation_status,
                self.options.captcha_handler_command.as_deref(),
            )
            .await?;
            if request.wait_for.images {
                wait_for_images(
                    &page,
                    request.wait_for.timeout_ms.min(limits.wait_timeout_ms),
                )
                .await?;
            }
        }
        hosted_gate!();
        if request.deterministic.enabled && request.deterministic.wait_for_fonts {
            page.evaluate_expression("() => document.fonts?.ready")
                .await
                .ok();
        }
        let failed_requests: Vec<Value> = assertion_failures.lock().await.clone();
        let mut matched_patterns = std::collections::HashSet::new();
        self.check_assertions(&page, &request, &failed_requests, &mut matched_patterns)
            .await?;
        hosted_gate!();

        let mut artifact = if matches!(
            request.output,
            OutputFormat::Webm | OutputFormat::Mp4 | OutputFormat::Gif
        ) {
            self.render_video(
                &page,
                &context,
                &request,
                limits,
                navigation_status,
                blocked_subresources.load(Ordering::SeqCst),
            )
            .await?
        } else if !matches!(
            request.output,
            OutputFormat::Png | OutputFormat::Jpeg | OutputFormat::Webp | OutputFormat::Avif
        ) {
            let mut artifact = if request.output == OutputFormat::Metadata {
                let artifact = Self::render_metadata(&page, &request).await?;
                let mut document: Value = serde_json::from_slice(&artifact.body)
                    .map_err(|e| RenderError::internal(e.to_string()))?;
                if let Some(obj) = document.as_object_mut() {
                    obj.insert("schema_version".into(), json!(1));
                    obj.insert("source_type".into(), json!(request.source_type()));
                    obj.insert("final_url".into(), json!(page.url()));
                    obj.insert(
                        "navigation_status".into(),
                        navigation_status.map(Value::from).unwrap_or(Value::Null),
                    );
                    obj.insert(
                        "blocked_subresources".into(),
                        json!(blocked_subresources.load(Ordering::SeqCst)),
                    );
                }
                RenderArtifact::new(
                    serde_json::to_vec(&document).unwrap_or_default(),
                    artifact.media_type,
                    artifact.filename,
                )
            } else {
                Self::render_document_output(&page, &request, limits).await?
            };
            image_utils::enforce_bytes(artifact.body.len(), limits.output_bytes)?;
            if let Some(obj) = artifact.metadata.as_object_mut() {
                obj.insert(
                    "navigation_status".into(),
                    navigation_status.map(Value::from).unwrap_or(Value::Null),
                );
                obj.insert("final_url".into(), json!(page.url()));
                obj.insert(
                    "blocked_subresources".into(),
                    json!(blocked_subresources.load(Ordering::SeqCst)),
                );
                obj.insert("output_count".into(), json!(1));
            } else {
                artifact.metadata = json!({"navigation_status":navigation_status,"final_url":page.url(),"blocked_subresources":blocked_subresources.load(Ordering::SeqCst),"output_count":1});
            }
            artifact
        } else {
            self.capture_image(
                &page,
                &context,
                cdp_session.as_ref(),
                &request,
                limits,
                navigation_status,
                blocked_subresources.load(Ordering::SeqCst),
            )
            .await?
        };
        hosted_gate!();
        if request.side_outputs.as_ref().is_some_and(|v| !v.is_empty())
            || request
                .image
                .thumbnails
                .as_ref()
                .is_some_and(|v| !v.is_empty())
        {
            artifact =
                Self::multi_artifact_bundle(&page, &context, &request, artifact, limits).await?;
        }
        if request.diagnostics.bundle {
            artifact = self
                .assemble_diagnostic_bundle(
                    &page,
                    artifact,
                    &request,
                    limits,
                    &network_requests,
                    tracing.as_ref(),
                )
                .await?;
        }
        if request.certification.enabled {
            let secret = std::env::var("VIPERCAPTURE_CERTIFICATION_SECRET").unwrap_or_default();
            if secret.len() < 32 {
                return Err(RenderError::new(
                    "certification_disabled",
                    "Certified captures require VIPERCAPTURE_CERTIFICATION_SECRET with at least 32 bytes.",
                    503,
                    false,
                ));
            }
            let certified = tokio::task::spawn_blocking({
                let artifact = artifact.clone();
                move || certify_artifact(&artifact, &secret)
            })
            .await
            .map_err(|e| RenderError::internal(e.to_string()))??;
            image_utils::enforce_bytes(certified.len(), limits.output_bytes)?;
            artifact =
                RenderArtifact::new(certified, "application/zip", "vipercapture-certified.zip")
                    .with_metadata(artifact.metadata.clone());
        }
        hosted_gate!();
        let saved_state = if request.save_profile {
            Some(context.storage_state(None).await.map_err(map_pw)?)
        } else {
            None
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), context.close()).await;
        context_guard.disarm();
        Ok((artifact, saved_state))
    }

    async fn assemble_diagnostic_bundle(
        &self,
        page: &Page,
        artifact: RenderArtifact,
        request: &RenderRequest,
        limits: &RenderLimits,
        network_requests: &Arc<Mutex<Vec<protocol::Request>>>,
        tracing: Option<&protocol::tracing::Tracing>,
    ) -> RenderResult<RenderArtifact> {
        use crate::diagnostics as diag;
        // Enrich stored responses into network events while the context is
        // still open; driver lookups fail after close.
        let mut events: Vec<Value> = Vec::new();
        {
            let finished_requests = network_requests.lock().await;
            for req in finished_requests.iter() {
                let Some(response) = req.response().await.ok().flatten() else {
                    continue;
                };
                let url = response.url().to_string();
                let status = response.status();
                let status_text = response.status_text().to_string();
                let response_headers_array: Vec<(String, String)> =
                    match response.headers_array().await {
                        Ok(entries) => entries
                            .iter()
                            .map(|entry| (entry.name.clone(), entry.value.clone()))
                            .collect(),
                        Err(_) => response
                            .headers()
                            .iter()
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect(),
                    };
                let method = req.method();
                let resource_type = req.resource_type().to_string();
                let request_url = req.url();
                let request_headers: Vec<(String, String)> = match req.headers_array().await {
                    Ok(entries) => entries
                        .iter()
                        .map(|entry| (entry.name.clone(), entry.value.clone()))
                        .collect(),
                    Err(_) => req
                        .headers()
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect(),
                };
                let mut timing = json!({});
                if let Ok(raw) = req.timing().await {
                    timing = json!({
                        "startTime": raw.start_time,
                        "domainLookupStart": raw.domain_lookup_start,
                        "domainLookupEnd": raw.domain_lookup_end,
                        "connectStart": raw.connect_start,
                        "secureConnectionStart": raw.secure_connection_start,
                        "connectEnd": raw.connect_end,
                        "requestStart": raw.request_start,
                        "responseStart": raw.response_start,
                        "responseEnd": raw.response_end,
                    });
                }
                let mut combined: Vec<(String, String)> = request_headers.clone();
                combined.extend(response_headers_array.iter().cloned());
                let observed = response.http_version().await.ok();
                let version = diag::har_http_version(observed.as_deref(), &url, &combined);
                let mime_type = diag::mime_type_from_headers(&response_headers_array);
                let content_size = diag::decoded_content_size(&response_headers_array);
                let body_size = diag::content_size_from_headers(&response_headers_array);
                let mut started =
                    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                if let Some(start_ms) = timing.get("startTime").and_then(Value::as_f64) {
                    if start_ms > 1e11 {
                        if let Some(stamp) =
                            chrono::DateTime::from_timestamp_millis(start_ms as i64)
                        {
                            started = stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                        }
                    }
                }
                let safe_request = diag::safe_har_headers(&request_headers);
                let safe_response = diag::safe_har_headers(&response_headers_array);
                let mut redirect = String::new();
                for header in &safe_response {
                    if header
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .eq_ignore_ascii_case("location")
                    {
                        redirect = header
                            .get("value")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        break;
                    }
                }
                events.push(json!({
                    "timestamp": started,
                    "method": method,
                    "url": diag::diagnostic_url(&url),
                    "status": status,
                    "status_text": status_text,
                    "resource_type": resource_type,
                    "http_version": version,
                    "request_headers": safe_request,
                    "response_headers": safe_response,
                    "mime_type": mime_type,
                    "content_size": content_size,
                    "body_size": body_size,
                    "timing": timing,
                    "redirect_url": redirect,
                    "_request_url": request_url,
                }));
            }
        }
        // Backfill unknown versions from Resource Timing on every engine.
        if request.diagnostics.include_har
            || request.diagnostics.include_network
            || request.diagnostics.include_warc
        {
            if let Ok(raw) = page
                .evaluate::<Value, Value>(crate::diagnostics::PERFORMANCE_PROTOCOL_SCRIPT, None)
                .await
            {
                if let Some(map) = raw.as_object() {
                    diag::apply_observed_http_versions(&mut events, map);
                }
            }
        }
        // Stop tracing and redact the archive.
        let mut trace_zip: Option<Vec<u8>> = None;
        if let Some(tracing) = tracing {
            let directory =
                tempfile::tempdir().map_err(|e| RenderError::internal(e.to_string()))?;
            let path = directory.path().join("trace.zip");
            let stopped = tracing
                .stop(Some(
                    protocol::TracingStopOptions::default()
                        .path(path.to_string_lossy().to_string()),
                ))
                .await;
            if stopped.is_ok() {
                let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
                if size > limits.output_bytes as u64 {
                    return Err(RenderError::new(
                        "output_too_large",
                        "The raw trace exceeds the output limit.",
                        413,
                        false,
                    ));
                }
                if let Ok(bytes) = std::fs::read(&path) {
                    let limit = limits.output_bytes;
                    let redacted = tokio::task::spawn_blocking(move || {
                        diag::redact_trace_archive(&bytes, limit)
                    })
                    .await
                    .map_err(|e| RenderError::internal(e.to_string()))??;
                    trace_zip = Some(redacted);
                }
            } else {
                tracing.stop(None).await.ok();
            }
        }
        let mut console: Vec<Value> = Vec::new();
        for message in page
            .console_messages()
            .iter()
            .take(crate::diagnostics::MAX_DIAGNOSTIC_EVENTS)
        {
            console.push(json!({"type":message.type_(),"text":message.text().chars().take(4096).collect::<String>()}));
        }
        let body_bytes = artifact.body.clone();
        let filename = artifact.filename.clone();
        let media_type = artifact.media_type.clone();
        let metadata = artifact.metadata.clone();
        let include_console = request.diagnostics.include_console;
        let include_network = request.diagnostics.include_network;
        let include_har = request.diagnostics.include_har;
        let include_warc = request.diagnostics.include_warc;
        let output_limit = limits.output_bytes;
        let body = tokio::task::spawn_blocking(move || {
            diag::diagnostic_bundle(
                &body_bytes,
                &filename,
                &media_type,
                &metadata,
                &console,
                &events,
                include_console,
                include_network,
                include_har,
                include_warc,
                trace_zip,
                output_limit,
            )
        })
        .await
        .map_err(|e| RenderError::internal(e.to_string()))??;
        Ok(
            RenderArtifact::new(body, "application/zip", "vipercapture-diagnostics.zip")
                .with_metadata(artifact.metadata.clone()),
        )
    }

    async fn capture_image(
        &self,
        page: &Page,
        _context: &BrowserContext,
        cdp_session: Option<&protocol::CDPSession>,
        request: &RenderRequest,
        limits: &RenderLimits,
        navigation_status: Option<u16>,
        blocked_subresources: usize,
    ) -> RenderResult<RenderArtifact> {
        if uses_selector_capture(request) {
            // handled inside width/height calculation below
        }
        let mut width = request.viewport.width as f64;
        let mut height = request.viewport.height as f64;
        let mut explicit_clip: Option<ScreenshotClip> = None;
        if let Some(selector) = &request.selector {
            let locator = page.locator(selector.clone()).first();
            let visible = locator.is_visible().await.map_err(|e| {
                if invalid_selector(&e) {
                    RenderError::new(
                        "selector_invalid",
                        "The capture selector is invalid.",
                        422,
                        false,
                    )
                } else {
                    map_pw(e)
                }
            })?;
            if !visible {
                return Err(RenderError::new(
                    "selector_not_found",
                    "The capture selector did not resolve to a visible element.",
                    404,
                    false,
                ));
            }
            let bounding = locator
                .bounding_box()
                .await
                .map_err(map_pw)?
                .ok_or_else(|| {
                    RenderError::new(
                        "selector_not_found",
                        "The capture selector did not resolve to a visible element.",
                        404,
                        false,
                    )
                })?;
            width = bounding.width;
            height = bounding.height;
            ensure_dimensions(width, height, request.viewport.device_scale_factor, limits)?;
            explicit_clip = Some(ScreenshotClip {
                x: bounding.x,
                y: bounding.y,
                width,
                height,
            });
        } else if let Some(clip) = &request.clip {
            let (page_width, page_height) = measure_page_dimensions(page).await?;
            if clip.x + clip.width > page_width || clip.y + clip.height > page_height {
                return Err(RenderError::new("clip_out_of_bounds", "The requested clip extends beyond the rendered document.", 422, false).details(json!({"document_width":page_width.ceil() as u64,"document_height":page_height.ceil() as u64})));
            }
            width = clip.width;
            height = clip.height;
            ensure_dimensions(width, height, request.viewport.device_scale_factor, limits)?;
            explicit_clip = Some(ScreenshotClip {
                x: clip.x,
                y: clip.y,
                width,
                height,
            });
        } else if request.full_page {
            let (page_width, page_height) = measure_page_dimensions(page).await?;
            width = if request.preserve_viewport_width {
                request.viewport.width as f64
            } else {
                page_width.max(request.viewport.width as f64)
            };
            height = page_height.max(request.viewport.height as f64);
            if let Some(slices) = &request.slices {
                // Slices encode incrementally, so the aggregate is never
                // allocated: Python validates the width, the page height
                // against the tall-page limit, and one slice against the
                // viewport dimensions — not the full capture.
                ensure_full_page(
                    width,
                    1.0,
                    request.viewport.device_scale_factor,
                    limits,
                    request.viewport.width as f64,
                )?;
                if height > limits.max_full_page_height as f64 {
                    return Err(RenderError::new(
                        "page_too_tall",
                        "The page is too tall to capture safely.",
                        413,
                        false,
                    )
                    .details(json!({"max_full_page_height":limits.max_full_page_height})));
                }
                ensure_dimensions(
                    width,
                    height.min(slices.height as f64),
                    request.viewport.device_scale_factor,
                    limits,
                )?;
            } else {
                ensure_full_page(
                    width,
                    height,
                    request.viewport.device_scale_factor,
                    limits,
                    request.viewport.width as f64,
                )?;
            }
        }
        let resizing = request.image.width.is_some() || request.image.height.is_some();
        let screenshot_output = if resizing
            || request.output == OutputFormat::Avif
            || (request.engine != BrowserEngine::Chromium && request.output == OutputFormat::Webp)
        {
            OutputFormat::Png
        } else {
            request.output
        };
        let encode_started = Instant::now();
        let image = if request.slices.is_some() {
            Vec::new()
        } else if let Some(session) = cdp_session {
            // CDP clips are document-relative while Playwright bounding boxes
            // are viewport-relative, so the scroll offset has to be measured
            // and added back. Python applies the same correction; without it
            // any capture after a scroll action shoots the wrong region.
            let mut scroll_x = 0.0;
            let mut scroll_y = 0.0;
            if !request.full_page && request.clip.is_none() {
                if let Ok(value) = page
                    .evaluate::<(), Value>("() => ({x: window.scrollX, y: window.scrollY})", None)
                    .await
                {
                    scroll_x = value.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    scroll_y = value.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                }
            }
            let (clip_x, clip_y) = if let Some(clip) = &request.clip {
                (clip.x, clip.y)
            } else if request.full_page {
                (0.0, 0.0)
            } else if let Some(explicit) = explicit_clip {
                (explicit.x + scroll_x, explicit.y + scroll_y)
            } else {
                (scroll_x, scroll_y)
            };
            let clip = Some(
                json!({"x":clip_x,"y":clip_y,"width":width,"height":height,"scale":request.viewport.device_scale_factor}),
            );
            capture_cdp_image(
                session,
                screenshot_output,
                clip,
                request.image.quality,
                request.image.transparent_background,
                request.image.optimize_for_speed,
                true,
            )
            .await?
        } else {
            let mut builder = ScreenshotOptions::builder()
                .screenshot_type(screenshot_type(screenshot_output))
                .animations(protocol::Animations::Disabled)
                .omit_background(request.image.transparent_background)
                .full_page(request.full_page);
            if let Some(clip) = explicit_clip {
                builder = builder.clip(clip);
            }
            if screenshot_output == OutputFormat::Jpeg {
                builder = builder.quality(request.image.quality.unwrap_or(80).clamp(1, 100) as u8);
            }
            page.screenshot(Some(builder.build()))
                .await
                .map_err(map_pw)?
        };
        if request.slices.is_some() {
            return self
                .capture_slices(
                    page,
                    cdp_session,
                    request,
                    limits,
                    navigation_status,
                    blocked_subresources,
                    width,
                    height,
                    screenshot_output,
                )
                .await;
        }
        if image.is_empty() {
            return Err(RenderError::new(
                "empty_output",
                "The renderer produced an empty image.",
                502,
                true,
            ));
        }
        let mut final_width = (width * request.viewport.device_scale_factor).ceil() as u32;
        let mut final_height = (height * request.viewport.device_scale_factor).ceil() as u32;
        let body = if resizing || screenshot_output != request.output {
            let encoded = tokio::task::spawn_blocking({
                let image = image.clone();
                let output = request.output;
                let quality = request.image.quality;
                let w = request.image.width;
                let h = request.image.height;
                let maxb = limits.output_bytes;
                let maxp = limits.max_pixels;
                move || image_utils::process_image(&image, output, quality, w, h, false, maxb, maxp)
            })
            .await
            .map_err(|e| RenderError::internal(e.to_string()))??;
            final_width = encoded.width;
            final_height = encoded.height;
            encoded.bytes
        } else {
            image
        };
        image_utils::enforce_bytes(body.len(), limits.output_bytes)?;
        let encode_ms = encode_started.elapsed().as_millis() as u64;
        Ok(RenderArtifact::new(body, image_utils::content_type(request.output), format!("vipercapture.{}", extension(request.output))).with_metadata(json!({
            "width":final_width,"height":final_height,"navigation_status":navigation_status,"final_url":page.url(),
            "blocked_subresources":blocked_subresources,"output_count":1,"encode_ms":encode_ms
        })))
    }

    async fn capture_slices(
        &self,
        page: &Page,
        cdp_session: Option<&protocol::CDPSession>,
        request: &RenderRequest,
        limits: &RenderLimits,
        navigation_status: Option<u16>,
        blocked_subresources: usize,
        width: f64,
        height: f64,
        screenshot_output: OutputFormat,
    ) -> RenderResult<RenderArtifact> {
        let slices = request.slices.clone().expect("validated");
        let step = slices.height - slices.overlap;
        let encode_started = Instant::now();
        let mut entries = Vec::new();
        let mut manifest = Vec::new();
        let mut total = 0usize;
        let mut index = 0u32;
        let mut top = 0u32;
        let ceil_height = height.ceil() as u32;
        while top < ceil_height {
            let bottom = (top + slices.height).min(ceil_height);
            let clip = json!({"x":0.0,"y":top as f64,"width":width,"height":(bottom-top) as f64,"scale":request.viewport.device_scale_factor});
            let part = if let Some(session) = cdp_session {
                capture_cdp_image(
                    session,
                    screenshot_output,
                    Some(clip),
                    request.image.quality,
                    request.image.transparent_background,
                    request.image.optimize_for_speed,
                    true,
                )
                .await?
            } else {
                page.screenshot(Some(
                    ScreenshotOptions::builder()
                        .screenshot_type(screenshot_type(screenshot_output))
                        .clip(ScreenshotClip {
                            x: 0.0,
                            y: top as f64,
                            width,
                            height: (bottom - top) as f64,
                        })
                        .animations(protocol::Animations::Disabled)
                        .omit_background(request.image.transparent_background)
                        .build(),
                ))
                .await
                .map_err(map_pw)?
            };
            total += part.len();
            if total > limits.output_bytes {
                return Err(RenderError::new(
                    "output_too_large",
                    "The rendered slices exceed the output limit.",
                    413,
                    false,
                ));
            }
            let name = format!("slices/{index:04}.{}", extension(request.output));
            entries.push((name.clone(), part));
            let scale = request.viewport.device_scale_factor;
            manifest.push(json!({"file":name,"top":(top as f64*scale).ceil() as u32,"bottom":(bottom as f64*scale).ceil() as u32}));
            if bottom >= ceil_height {
                break;
            }
            top += step;
            index += 1;
        }
        entries.push(("manifest.json".into(), serde_json::to_vec(&json!({"schema_version":1,"width":(width*request.viewport.device_scale_factor).ceil() as u32,"height":(height*request.viewport.device_scale_factor).ceil() as u32,"slices":manifest})).unwrap_or_default()));
        let body = write_zip(&entries)?;
        image_utils::enforce_bytes(body.len(), limits.output_bytes)?;
        Ok(RenderArtifact::new(body, "application/zip", "vipercapture-slices.zip").with_metadata(json!({
            "width":(width*request.viewport.device_scale_factor).ceil() as u32,
            "height":(height*request.viewport.device_scale_factor).ceil() as u32,
            "navigation_status":navigation_status,"final_url":page.url(),"blocked_subresources":blocked_subresources,
            "output_count":manifest.len(),"encode_ms":encode_started.elapsed().as_millis() as u64
        })))
    }

    async fn render_video(
        &self,
        page: &Page,
        _context: &BrowserContext,
        request: &RenderRequest,
        limits: &RenderLimits,
        navigation_status: Option<u16>,
        blocked_subresources: usize,
    ) -> RenderResult<RenderArtifact> {
        use crate::video as video_pipeline;
        let options = request.video.clone().unwrap_or_default();
        // RAII workspace: every error return and a dropped render future
        // reclaims the frames, where the manual cleanup used to leak them.
        let video_workspace =
            tempfile::tempdir().map_err(|e| RenderError::internal(e.to_string()))?;
        let video_dir = video_workspace.path().to_path_buf();
        let format = match request.output {
            OutputFormat::Webm => video_pipeline::VideoFormat::Webm,
            OutputFormat::Mp4 => video_pipeline::VideoFormat::Mp4,
            OutputFormat::Gif => video_pipeline::VideoFormat::Gif,
            _ => {
                return Err(RenderError::internal(
                    "render_video called for a non-video output",
                ));
            }
        };
        let hardware = self.options.hardware_video;
        let final_url = page.url();
        let (final_path, actual_duration_ms) = if request.full_page {
            // Synthetic scrolling video: one tall full-page capture animated by FFmpeg.
            // Python validates the page dimensions before taking it — the
            // capture is a single image as tall as the page.
            let (page_width, page_height) = measure_page_dimensions(page).await?;
            ensure_full_page(
                page_width,
                page_height,
                1.0,
                limits,
                request.viewport.width as f64,
            )?;
            let source_path = video_dir.join("full-page.png");
            let bytes = page
                .screenshot(Some(
                    ScreenshotOptions::builder()
                        .screenshot_type(ScreenshotType::Png)
                        .full_page(true)
                        .omit_background(true)
                        .animations(protocol::Animations::Disabled)
                        .build(),
                ))
                .await
                .map_err(map_pw)?;
            tokio::fs::write(&source_path, &bytes)
                .await
                .map_err(|e| RenderError::internal(e.to_string()))?;
            let final_path = video_dir.join(format!("final.{}", request.output.as_str()));
            video_pipeline::encode_scrolling_media(
                &source_path,
                &final_path,
                format,
                request.viewport.width,
                request.viewport.height,
                options.duration_ms,
                options.fps,
                options.bitrate_mbps,
                options.transparent_background,
                hardware,
            )
            .await?;
            page.close().await.ok();
            (final_path, options.duration_ms as i64)
        } else {
            if options.scroll {
                let mut elapsed = 0u32;
                while elapsed < options.duration_ms {
                    let arg = json!(options.scroll_step);
                    let _: Value = page
                        .evaluate(
                            "step => window.scrollBy({top: step, left: 0, behavior: 'smooth'})",
                            Some(&arg),
                        )
                        .await
                        .map_err(map_pw)?;
                    let delay = options.scroll_delay_ms.min(options.duration_ms - elapsed);
                    tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                    elapsed += delay;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(options.duration_ms as u64)).await;
            }
            let video = page.video().ok_or_else(|| {
                RenderError::new(
                    "video_unavailable",
                    "Chromium video recording is unavailable.",
                    500,
                    true,
                )
            })?;
            page.close().await.ok();
            let path = video.path().await.map_err(map_pw)?;
            let trimmed_path = video_dir.join("trimmed.webm");
            let intermediate_bitrate = if request.output == OutputFormat::Mp4 {
                40
            } else {
                options.bitrate_mbps
            };
            let actual = video_pipeline::trim_webm(
                std::path::Path::new(&path),
                &trimmed_path,
                options.duration_ms,
                options.fps,
                intermediate_bitrate,
                hardware,
            )
            .await?;
            let final_path = if request.output == OutputFormat::Webm {
                trimmed_path
            } else {
                let converted = video_dir.join(format!("final.{}", request.output.as_str()));
                video_pipeline::transcode_video(
                    &trimmed_path,
                    &converted,
                    format,
                    options.fps,
                    options.bitrate_mbps,
                    hardware,
                )
                .await?;
                converted
            };
            (final_path, actual)
        };
        let size = tokio::fs::metadata(&final_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if size == 0 {
            return Err(RenderError::new(
                "empty_output",
                "The renderer produced an empty video.",
                502,
                true,
            ));
        }
        if size as usize > limits.output_bytes {
            return Err(RenderError::new(
                "output_too_large",
                "The rendered video exceeds the output limit.",
                413,
                false,
            ));
        }
        let body = tokio::fs::read(&final_path)
            .await
            .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok(RenderArtifact::new(body, image_utils::content_type(request.output), format!("vipercapture.{}", extension(request.output))).with_metadata(json!({
            "width":request.viewport.width,"height":request.viewport.height,"duration_ms":actual_duration_ms,
            "navigation_status":navigation_status,"final_url":final_url,"blocked_subresources":blocked_subresources,"output_count":1
        })))
    }
}

fn certify_artifact(artifact: &RenderArtifact, secret: &str) -> RenderResult<Vec<u8>> {
    use sha2::Digest;
    let seed = sha2::Sha256::digest(secret.as_bytes());
    let mut seed_bytes = [0u8; 32];
    seed_bytes.copy_from_slice(&seed);
    let private_key = SigningKey::from_bytes(&seed_bytes);
    let public_key = private_key.verifying_key().to_bytes();
    let manifest = json!({
        "schema_version":1,
        "algorithm":"Ed25519",
        "created_at_unix_ms":chrono::Utc::now().timestamp_millis(),
        "artifact":{
            "filename":artifact.filename,
            "media_type":artifact.media_type,
            "bytes":artifact.body.len(),
            "sha256":hex::encode(sha2::Sha256::digest(&artifact.body)),
        },
        "public_key":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(public_key),
    });
    let canonical = crate::contract::canonical_json_string(&manifest);
    let signature = private_key.sign(canonical.as_bytes());
    write_zip(&[
        (artifact.filename.clone(), artifact.body.clone()),
        (
            "manifest.json".into(),
            format!("{canonical}\n").into_bytes(),
        ),
        (
            "manifest.sig".into(),
            format!(
                "{}\n",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature.to_bytes())
            )
            .into_bytes(),
        ),
    ])
}

fn uses_selector_capture(request: &RenderRequest) -> bool {
    request.selector.is_some()
}

async fn capture_cdp_image(
    session: &protocol::CDPSession,
    output: OutputFormat,
    clip: Option<Value>,
    quality: Option<u32>,
    transparent: bool,
    optimize_for_speed: bool,
    capture_beyond_viewport: bool,
) -> RenderResult<Vec<u8>> {
    if transparent {
        session
            .send(
                "Emulation.setDefaultBackgroundColorOverride",
                Some(json!({"color":{"r":0,"g":0,"b":0,"a":0}})),
            )
            .await
            .ok();
    }
    let mut params = json!({"format":output.as_str(),"fromSurface":true,"captureBeyondViewport":capture_beyond_viewport});
    if let Some(clip) = clip {
        params["clip"] = clip;
    }
    if optimize_for_speed && matches!(output, OutputFormat::Png | OutputFormat::Webp) {
        params["optimizeForSpeed"] = json!(true);
    }
    if matches!(output, OutputFormat::Jpeg | OutputFormat::Webp) {
        params["quality"] = json!(quality.unwrap_or(80).clamp(1, 100));
    }
    let result = session.send("Page.captureScreenshot", Some(params)).await;
    if transparent {
        session
            .send("Emulation.setDefaultBackgroundColorOverride", None)
            .await
            .ok();
    }
    let result = result.map_err(map_pw)?;
    let inner = result.get("result").unwrap_or(&result);
    let data = inner.get("data").and_then(Value::as_str).ok_or_else(|| {
        RenderError::new(
            "empty_output",
            "The renderer produced an empty image.",
            502,
            true,
        )
    })?;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| RenderError::internal(format!("Screenshot bytes could not be decoded: {e}")))
}

/// Query the browser's real user agent once per process and strip the
/// HeadlessChrome marker, mirroring the Python stealth behaviour.
async fn introspect_browser_user_agent(browser: &Browser) -> Option<String> {
    // Only a successful introspection is cached; a browser that failed to
    // answer once must not suppress the stealth user agent for the life of
    // the process.
    static UA: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    UA.get_or_try_init(|| async {
        let introspect = async {
            let page = browser.new_page().await.ok()?;
            let value = page
                .evaluate::<(), Value>("() => navigator.userAgent", None)
                .await
                .ok();
            page.close().await.ok();
            let raw = value?.as_str()?.to_string();
            Some(raw.replace("HeadlessChrome/", "Chrome/"))
        };
        introspect.await.ok_or(())
    })
    .await
    .ok()
    .cloned()
}

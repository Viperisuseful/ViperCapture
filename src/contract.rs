use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::net::IpAddr;
use url::Url;

pub const MAX_SOURCE_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_HEADERS: usize = 32;
pub const MAX_HEADER_NAME_BYTES: usize = 128;
pub const MAX_HEADER_VALUE_BYTES: usize = 4 * 1024;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_SELECTOR_CHARS: usize = 2_048;
pub const MAX_WAIT_TEXT_CHARS: usize = 4_096;
pub const MAX_CUSTOM_CSS_BYTES: usize = 64 * 1024;
pub const MAX_MULTI_VIEWPORTS: usize = 3;
pub const MAX_FAIL_STATUSES: usize = 32;
pub const MAX_ACTIONS: usize = 32;
pub const MAX_ACTION_VALUE_CHARS: usize = 16_384;
pub const MAX_BLOCK_PATTERNS: usize = 64;
pub const MAX_COOKIES: usize = 64;
pub const MAX_ASSERTIONS: usize = 32;
pub const MAX_PDF_PAGES: u32 = 50;
pub const MAX_ELEMENT_SELECTORS: usize = 32;
pub const MAX_THUMBNAILS: usize = 5;

#[derive(Debug, Clone)]
pub struct ContractError(pub String);

impl std::fmt::Display for ContractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ContractError {}

fn err<T>(message: impl Into<String>) -> Result<T, ContractError> {
    Err(ContractError(message.into()))
}

macro_rules! string_enum {
    ($name:ident { $($variant:ident = $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $value)] $variant),+
        }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) }
        }
    };
}

string_enum!(OutputFormat {
    Png = "png", Jpeg = "jpeg", Webp = "webp", Pdf = "pdf", Html = "html",
    Markdown = "markdown", Metadata = "metadata", Webm = "webm", Mp4 = "mp4",
    Gif = "gif", Avif = "avif",
});
string_enum!(SideOutputFormat { Html = "html", Markdown = "markdown", Metadata = "metadata", Mhtml = "mhtml" });
string_enum!(BrowserEngine { Chromium = "chromium", Firefox = "firefox", Webkit = "webkit" });
string_enum!(DevicePreset { Desktop = "desktop", Iphone14 = "iphone_14", Pixel7 = "pixel_7", Ipad = "ipad" });
string_enum!(ColorScheme { Light = "light", Dark = "dark", NoPreference = "no-preference" });
string_enum!(ReducedMotion { Reduce = "reduce", NoPreference = "no-preference" });
string_enum!(MediaEmulation { Screen = "screen", Print = "print" });
string_enum!(WaitEvent { DomContentLoaded = "domcontentloaded", Load = "load", NetworkIdle = "networkidle" });
string_enum!(WaitSelectorState { Visible = "visible", Attached = "attached", Hidden = "hidden", Detached = "detached" });
string_enum!(LazyLoadMode { None = "none", Adaptive = "adaptive", Thorough = "thorough" });
string_enum!(CaptureProfile { Preview = "preview", Accurate = "accurate" });
string_enum!(ActionType { Click = "click", Hover = "hover", Fill = "fill", Press = "press", Select = "select", Scroll = "scroll", Wait = "wait", Hide = "hide", Javascript = "javascript" });
string_enum!(ResourceType { Document = "document", Stylesheet = "stylesheet", Image = "image", Media = "media", Font = "font", Script = "script", Texttrack = "texttrack", Xhr = "xhr", Fetch = "fetch", Eventsource = "eventsource", Websocket = "websocket", Manifest = "manifest", Other = "other" });
string_enum!(ExtractMode { Document = "document", Article = "article" });
string_enum!(PdfMode { Print = "print", SinglePage = "single_page" });
string_enum!(PaperSize { A0 = "A0", A1 = "A1", A2 = "A2", A3 = "A3", A4 = "A4", A5 = "A5", A6 = "A6", Legal = "Legal", Letter = "Letter", Tabloid = "Tabloid" });
string_enum!(Orientation { Portrait = "portrait", Landscape = "landscape" });
string_enum!(ConsentMode { None = "none", Reject = "reject", Accept = "accept", Hide = "hide" });
string_enum!(CaptchaAction { Error = "error", Capture = "capture", External = "external" });

fn default_width() -> u32 {
    1280
}
fn default_height() -> u32 {
    720
}
fn default_dsf() -> f64 {
    1.0
}
fn default_true() -> bool {
    true
}
fn default_delay_timeout() -> u32 {
    15_000
}
fn default_captcha_timeout() -> u32 {
    120_000
}
fn default_video_duration() -> u32 {
    5_000
}
fn default_fps() -> u32 {
    60
}
fn default_bitrate() -> u32 {
    20
}
fn default_scroll_step() -> u32 {
    500
}
fn default_scroll_delay() -> u32 {
    250
}
fn default_margin() -> f64 {
    0.4
}
fn default_timestamp() -> u64 {
    1_700_000_000_000
}
fn default_seed() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Viewport {
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_dsf")]
    pub device_scale_factor: f64,
}
impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            device_scale_factor: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedViewport {
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_dsf")]
    pub device_scale_factor: f64,
    pub name: String,
    #[serde(default)]
    pub device: DevicePreset,
}
impl Default for DevicePreset {
    fn default() -> Self {
        Self::Desktop
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentOptions {
    #[serde(default)]
    pub device: DevicePreset,
    pub color_scheme: Option<ColorScheme>,
    pub reduced_motion: Option<ReducedMotion>,
    pub media: Option<MediaEmulation>,
    pub locale: Option<String>,
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeolocationOptions {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub accuracy: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyOptions {
    pub server: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub bypass: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CookieOptions {
    pub name: String,
    #[serde(default)]
    pub value: String,
    pub domain: String,
    #[serde(default = "slash")]
    pub path: String,
    pub expires: Option<f64>,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub secure: bool,
    #[serde(default = "lax")]
    pub same_site: String,
}
fn slash() -> String {
    "/".into()
}
fn lax() -> String {
    "Lax".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkOptions {
    #[serde(default = "default_true")]
    pub java_script_enabled: bool,
    pub user_agent: Option<String>,
    pub geolocation: Option<GeolocationOptions>,
    pub proxy: Option<ProxyOptions>,
    #[serde(default)]
    pub cookies: Vec<CookieOptions>,
    #[serde(default)]
    pub block_url_patterns: Vec<String>,
    #[serde(default)]
    pub block_resource_types: BTreeSet<ResourceType>,
    #[serde(default)]
    pub bypass_csp: bool,
    #[serde(default)]
    pub ignore_https_errors: bool,
}
impl Default for NetworkOptions {
    fn default() -> Self {
        serde_json::from_value(serde_json::json!({})).expect("empty network options deserialize")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    #[serde(rename = "type")]
    pub action_type: ActionType,
    pub selector: Option<String>,
    pub value: Option<String>,
    pub values: Option<Vec<String>>,
    pub key: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    #[serde(default)]
    pub delay_ms: u32,
    #[serde(default = "default_delay_timeout")]
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssertionOptions {
    #[serde(default)]
    pub content_includes: Vec<String>,
    #[serde(default)]
    pub content_excludes: Vec<String>,
    #[serde(default)]
    pub request_failures: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElementExtraction {
    pub selector: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryOptions {
    pub webhook_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsOptions {
    #[serde(default)]
    pub bundle: bool,
    #[serde(default = "default_true")]
    pub include_console: bool,
    #[serde(default = "default_true")]
    pub include_network: bool,
    #[serde(default)]
    pub include_har: bool,
    #[serde(default)]
    pub include_trace: bool,
    #[serde(default)]
    pub include_warc: bool,
}
impl Default for DiagnosticsOptions {
    fn default() -> Self {
        Self {
            bundle: false,
            include_console: true,
            include_network: true,
            include_har: false,
            include_trace: false,
            include_warc: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeterministicOptions {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_timestamp")]
    pub timestamp_ms: u64,
    #[serde(default = "default_seed")]
    pub random_seed: u32,
    #[serde(default = "default_true")]
    pub wait_for_fonts: bool,
}
impl Default for DeterministicOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            timestamp_ms: default_timestamp(),
            random_seed: 1,
            wait_for_fonts: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertificationOptions {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SliceOptions {
    pub height: u32,
    #[serde(default)]
    pub overlap: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoOptions {
    #[serde(default = "default_video_duration")]
    pub duration_ms: u32,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_bitrate")]
    pub bitrate_mbps: u32,
    #[serde(default)]
    pub scroll: bool,
    #[serde(default = "default_scroll_step")]
    pub scroll_step: u32,
    #[serde(default = "default_scroll_delay")]
    pub scroll_delay_ms: u32,
    #[serde(default)]
    pub transparent_background: bool,
}
impl Default for VideoOptions {
    fn default() -> Self {
        Self {
            duration_ms: 5000,
            fps: 60,
            bitrate_mbps: 20,
            scroll: false,
            scroll_step: 500,
            scroll_delay_ms: 250,
            transparent_background: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipOptions {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThumbnailOptions {
    pub name: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageOptions {
    pub quality: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub transparent_background: bool,
    #[serde(default)]
    pub optimize_for_speed: bool,
    pub thumbnails: Option<Vec<ThumbnailOptions>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdfMargins {
    #[serde(default = "default_margin")]
    pub top: f64,
    #[serde(default = "default_margin")]
    pub right: f64,
    #[serde(default = "default_margin")]
    pub bottom: f64,
    #[serde(default = "default_margin")]
    pub left: f64,
}
impl Default for PdfMargins {
    fn default() -> Self {
        Self {
            top: 0.4,
            right: 0.4,
            bottom: 0.4,
            left: 0.4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PdfOptions {
    #[serde(default)]
    pub mode: PdfMode,
    #[serde(default)]
    pub paper_size: PaperSize,
    #[serde(default)]
    pub orientation: Orientation,
    #[serde(default = "default_true")]
    pub print_background: bool,
    pub tagged: Option<bool>,
    #[serde(default)]
    pub margins: PdfMargins,
    pub header_template: Option<String>,
    pub footer_template: Option<String>,
    pub page_ranges: Option<String>,
}
impl Default for PdfMode {
    fn default() -> Self {
        Self::Print
    }
}
impl Default for PaperSize {
    fn default() -> Self {
        Self::A4
    }
}
impl Default for Orientation {
    fn default() -> Self {
        Self::Portrait
    }
}
impl Default for PdfOptions {
    fn default() -> Self {
        Self {
            mode: PdfMode::Print,
            paper_size: PaperSize::A4,
            orientation: Orientation::Portrait,
            print_background: true,
            tagged: None,
            margins: PdfMargins::default(),
            header_template: None,
            footer_template: None,
            page_ranges: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitOptions {
    #[serde(default)]
    pub event: WaitEvent,
    pub selector: Option<String>,
    #[serde(default)]
    pub selector_state: WaitSelectorState,
    pub text: Option<String>,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub delay_ms: u32,
    #[serde(default = "default_delay_timeout")]
    pub timeout_ms: u32,
}
impl Default for WaitEvent {
    fn default() -> Self {
        Self::Load
    }
}
impl Default for WaitSelectorState {
    fn default() -> Self {
        Self::Visible
    }
}
impl Default for WaitOptions {
    fn default() -> Self {
        Self {
            event: WaitEvent::Load,
            selector: None,
            selector_state: WaitSelectorState::Visible,
            text: None,
            images: false,
            delay_ms: 0,
            timeout_ms: 15000,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupOptions {
    #[serde(default)]
    pub consent_mode: ConsentMode,
    #[serde(default)]
    pub block_ads: bool,
    #[serde(default)]
    pub block_trackers: bool,
    #[serde(default)]
    pub block_chats: bool,
    #[serde(default)]
    pub block_newsletters: bool,
}
impl Default for ConsentMode {
    fn default() -> Self {
        Self::None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptchaOptions {
    #[serde(default)]
    pub action: CaptchaAction,
    pub solver: Option<String>,
    #[serde(default = "default_captcha_timeout")]
    pub timeout_ms: u32,
}
impl Default for CaptchaAction {
    fn default() -> Self {
        Self::Error
    }
}
impl Default for CaptchaOptions {
    fn default() -> Self {
        Self {
            action: CaptchaAction::Error,
            solver: None,
            timeout_ms: 120000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderRequest {
    pub url: Option<String>,
    pub html: Option<String>,
    pub markdown: Option<String>,
    pub base_url: Option<String>,
    #[serde(default)]
    pub engine: BrowserEngine,
    #[serde(default)]
    pub output: OutputFormat,
    #[serde(default)]
    pub viewport: Viewport,
    pub viewports: Option<Vec<NamedViewport>>,
    #[serde(default)]
    pub environment: EnvironmentOptions,
    #[serde(default)]
    pub network: NetworkOptions,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub assertions: AssertionOptions,
    pub elements: Option<Vec<ElementExtraction>>,
    pub side_outputs: Option<Vec<SideOutputFormat>>,
    #[serde(default)]
    pub delivery: DeliveryOptions,
    #[serde(default)]
    pub diagnostics: DiagnosticsOptions,
    #[serde(default)]
    pub deterministic: DeterministicOptions,
    #[serde(default)]
    pub certification: CertificationOptions,
    pub slices: Option<SliceOptions>,
    pub profile_id: Option<String>,
    #[serde(default)]
    pub save_profile: bool,
    pub video: Option<VideoOptions>,
    #[serde(default = "default_true")]
    pub full_page: bool,
    #[serde(default)]
    pub preserve_viewport_width: bool,
    #[serde(default)]
    pub lazy_load: LazyLoadMode,
    #[serde(default)]
    pub profile: CaptureProfile,
    pub cache_key: Option<String>,
    pub selector: Option<String>,
    pub clip: Option<ClipOptions>,
    pub custom_css: Option<String>,
    #[serde(default)]
    pub fail_on_status: Vec<u32>,
    #[serde(default)]
    pub image: ImageOptions,
    pub pdf: Option<PdfOptions>,
    #[serde(default)]
    pub extract_mode: ExtractMode,
    #[serde(default)]
    pub include_shadow_dom: bool,
    #[serde(default)]
    pub headers: Map<String, Value>,
    #[serde(default)]
    pub wait_for: WaitOptions,
    #[serde(default)]
    pub cleanup: CleanupOptions,
    #[serde(default = "default_true")]
    pub stealth: bool,
    #[serde(default)]
    pub captcha: CaptchaOptions,
    #[serde(default)]
    pub cache: bool,
    #[serde(default)]
    pub proceed_on_captcha: bool,
}
impl Default for BrowserEngine {
    fn default() -> Self {
        Self::Chromium
    }
}
impl Default for OutputFormat {
    fn default() -> Self {
        Self::Png
    }
}
impl Default for LazyLoadMode {
    fn default() -> Self {
        Self::Adaptive
    }
}
impl Default for CaptureProfile {
    fn default() -> Self {
        Self::Preview
    }
}
impl Default for ExtractMode {
    fn default() -> Self {
        Self::Document
    }
}

impl RenderRequest {
    pub fn parse_json(bytes: &[u8]) -> Result<Self, ContractError> {
        let value: Value =
            serde_json::from_slice(bytes).map_err(|e| ContractError(e.to_string()))?;
        Self::validate_value(value)
    }

    pub fn validate_value(mut value: Value) -> Result<Self, ContractError> {
        apply_capture_profile_wire(&mut value);
        let mut request: Self =
            serde_json::from_value(value).map_err(|e| ContractError(e.to_string()))?;
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&mut self) -> Result<(), ContractError> {
        validate_lengths(self)?;
        let sources = [
            self.url.is_some(),
            self.html.is_some(),
            self.markdown.is_some(),
        ]
        .iter()
        .filter(|v| **v)
        .count();
        if sources != 1 {
            return err("exactly one of url, html, or markdown is required");
        }
        for value in [&self.url, &self.base_url].into_iter().flatten() {
            validate_http_url(value)?;
        }
        if self.base_url.is_some() && self.url.is_some() {
            return err("base_url is accepted only with html or markdown input");
        }
        if !self.headers.is_empty() && self.url.is_none() && self.base_url.is_none() {
            return err("base_url is required for raw input custom headers");
        }
        if self.preserve_viewport_width && !self.full_page {
            return err("preserve_viewport_width requires full_page=true");
        }
        if self.save_profile && self.profile_id.is_none() {
            return err("save_profile requires profile_id");
        }
        if self.proceed_on_captcha {
            if self.captcha.action == CaptchaAction::External {
                return err("proceed_on_captcha cannot be combined with captcha.action=external");
            }
            self.captcha.action = CaptchaAction::Capture;
        }
        let is_image = matches!(
            self.output,
            OutputFormat::Png | OutputFormat::Jpeg | OutputFormat::Webp | OutputFormat::Avif
        );
        let is_video = matches!(
            self.output,
            OutputFormat::Webm | OutputFormat::Mp4 | OutputFormat::Gif
        );
        let has_bundle = self.side_outputs.as_ref().is_some_and(|v| !v.is_empty())
            || self
                .image
                .thumbnails
                .as_ref()
                .is_some_and(|v| !v.is_empty());
        if let Some(side) = &self.side_outputs {
            if side.is_empty() || side.len() > 4 {
                return err("side_outputs must contain 1 through 4 items");
            }
            if has_duplicates(side.iter().map(|v| v.as_str())) {
                return err("side_outputs must be unique");
            }
            if side.contains(&SideOutputFormat::Mhtml) && self.engine != BrowserEngine::Chromium {
                return err("MHTML side output requires the Chromium engine");
            }
        }
        for (label, value) in [("width", self.image.width), ("height", self.image.height)] {
            if let Some(v) = value {
                if !(1..=65_535).contains(&v) {
                    return err(format!("image {label} is outside its accepted range"));
                }
            }
        }
        if let Some(q) = self.image.quality {
            if !(1..=100).contains(&q) {
                return err("quality is outside its accepted range");
            }
        }
        if let Some(thumbs) = &self.image.thumbnails {
            if thumbs.is_empty() || thumbs.len() > MAX_THUMBNAILS {
                return err("thumbnails may contain at most 5 entries");
            }
            if has_duplicates(thumbs.iter().map(|v| v.name.as_str())) {
                return err("thumbnail names must be unique");
            }
            for thumb in thumbs {
                if thumb.width.is_none() && thumb.height.is_none() {
                    return err("thumbnail width or height is required");
                }
                for value in [thumb.width, thumb.height].into_iter().flatten() {
                    if !(10..=2_000).contains(&value) {
                        return err("thumbnail dimensions are outside their accepted range");
                    }
                }
            }
        }
        if has_bundle {
            if !is_image {
                return err("side outputs and thumbnails require an image output");
            }
            if self.viewports.is_some()
                || self.slices.is_some()
                || self.diagnostics.bundle
                || self.certification.enabled
                || self.cache
            {
                return err(
                    "artifact bundles cannot use viewports, slices, diagnostics, certification, or cache",
                );
            }
        }
        if self.preserve_viewport_width && !is_image {
            return err("preserve_viewport_width requires an image output");
        }
        if has_duplicates(self.fail_on_status.iter().copied()) {
            return err("fail_on_status values must be unique");
        }
        if self.fail_on_status.len() > MAX_FAIL_STATUSES
            || self.fail_on_status.iter().any(|s| !(100..=599).contains(s))
        {
            return err("fail_on_status values must be between 100 and 599");
        }
        if self.selector.is_some() && (self.full_page || !is_image) {
            return err("selector requires full_page=false and an image output");
        }
        if self.clip.is_some() && (self.full_page || !is_image) {
            return err("clip requires full_page=false and an image output");
        }
        if self.clip.is_some() && self.selector.is_some() {
            return err("clip and selector are mutually exclusive");
        }
        if let Some(viewports) = &self.viewports {
            if !is_image {
                return err("viewports requires PNG, JPEG, WebP, or AVIF output");
            }
            if self.full_page {
                return err("viewports requires full_page=false");
            }
            if self.selector.is_some() || self.clip.is_some() {
                return err("viewports cannot be combined with selector or clip");
            }
            if viewports.len() < 2 || viewports.len() > MAX_MULTI_VIEWPORTS {
                return err("viewports must contain 2 through 3 entries");
            }
            if has_duplicates(viewports.iter().map(|v| v.name.as_str())) {
                return err("viewports names must be unique");
            }
        }
        if self.diagnostics.bundle && self.viewports.is_some() {
            return err("diagnostic bundles cannot be combined with multi-viewports");
        }
        if (self.diagnostics.include_har
            || self.diagnostics.include_trace
            || self.diagnostics.include_warc)
            && !self.diagnostics.bundle
        {
            return err("HAR, trace, and WARC require diagnostics.bundle=true");
        }
        if self.certification.enabled && self.viewports.is_some() {
            return err("certification cannot be combined with multi-viewports");
        }
        if is_video {
            if self.video.is_none() {
                self.video = Some(VideoOptions::default());
            }
            if self.selector.is_some() || self.clip.is_some() || self.viewports.is_some() {
                return err("video cannot use selector, clip, or multi-viewports");
            }
            if self.diagnostics.include_trace {
                return err("video diagnostics support console, network, HAR, and WARC");
            }
            let video = self.video.as_ref().expect("video default");
            if video.transparent_background && !self.full_page {
                return err("transparent video requires full_page=true");
            }
            if video.transparent_background && self.output == OutputFormat::Mp4 {
                return err("MP4 does not support transparent video");
            }
        } else if self.video.is_some() {
            return err("video settings require WebM, MP4, or GIF output");
        }
        if self.slices.is_some() && (!is_image || !self.full_page || self.viewports.is_some()) {
            return err("slices require a single full-page image output");
        }
        if self.cache && (!is_image || self.viewports.is_some()) {
            return err("cache is accepted only for a single PNG, JPEG, WebP, or AVIF output");
        }
        if self.cache && self.diagnostics.bundle {
            return err("cache cannot be combined with a diagnostic bundle");
        }
        if self.cache && self.profile_id.is_some() {
            return err("cache cannot be combined with a persistent profile");
        }
        if self.cache_key.is_some() && !self.cache {
            return err("cache_key requires cache=true");
        }
        if self.image.quality.is_some()
            && !matches!(
                self.output,
                OutputFormat::Jpeg | OutputFormat::Webp | OutputFormat::Avif
            )
        {
            return err("quality is accepted only for JPEG, WebP, or AVIF");
        }
        if self.image.transparent_background
            && !matches!(
                self.output,
                OutputFormat::Png | OutputFormat::Webp | OutputFormat::Avif
            )
        {
            return err("transparent_background is accepted only for PNG, WebP, or AVIF");
        }
        if self.image.optimize_for_speed
            && !matches!(self.output, OutputFormat::Png | OutputFormat::Webp)
        {
            return err("optimize_for_speed is accepted only for PNG or WebP");
        }
        if self.image.optimize_for_speed && self.engine != BrowserEngine::Chromium {
            return err("optimize_for_speed requires the Chromium engine");
        }
        if (self.image.width.is_some() || self.image.height.is_some())
            && (!is_image || self.viewports.is_some() || self.slices.is_some())
        {
            return err("image width and height require a single image output");
        }
        if self.pdf.is_some() && self.output != OutputFormat::Pdf {
            return err("pdf settings require PDF output");
        }
        if self.output == OutputFormat::Pdf && self.pdf.is_none() {
            self.pdf = Some(PdfOptions::default());
        }
        if self.output == OutputFormat::Pdf && self.engine != BrowserEngine::Chromium {
            return err("PDF output requires the Chromium engine");
        }
        if self
            .pdf
            .as_ref()
            .is_some_and(|p| p.mode == PdfMode::SinglePage && p.page_ranges.is_some())
        {
            return err("single-page PDF cannot use page_ranges");
        }
        let requested_document = matches!(self.output, OutputFormat::Html | OutputFormat::Markdown)
            || self.side_outputs.as_ref().is_some_and(|s| {
                s.iter()
                    .any(|v| matches!(v, SideOutputFormat::Html | SideOutputFormat::Markdown))
            });
        if self.extract_mode != ExtractMode::Document && !requested_document {
            return err("article extraction requires HTML or Markdown output");
        }
        if self.include_shadow_dom && !requested_document {
            return err("include_shadow_dom requires HTML or Markdown output");
        }
        validate_headers(&self.headers)?;
        Ok(())
    }

    pub fn source_type(&self) -> &'static str {
        if self.url.is_some() {
            "url"
        } else if self.html.is_some() {
            "html"
        } else {
            "markdown"
        }
    }
    pub fn credit_cost(&self) -> u32 {
        if let Some(v) = &self.viewports {
            v.len() as u32
        } else if self.output == OutputFormat::Pdf {
            2
        } else {
            1
        }
    }
    pub fn recorded_output_type(&self) -> &'static str {
        if self.viewports.is_some()
            || self.slices.is_some()
            || self.certification.enabled
            || self.diagnostics.bundle
            || self.side_outputs.is_some()
            || self.image.thumbnails.is_some()
        {
            "zip"
        } else {
            self.output.as_str()
        }
    }
}

fn apply_capture_profile_wire(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let profile = obj
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or("preview")
        .to_owned();
    if profile == "accurate" && !obj.contains_key("lazy_load") {
        obj.insert("lazy_load".into(), Value::String("thorough".into()));
    }
    let deterministic = obj
        .get("deterministic")
        .and_then(|v| v.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let output = obj
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or("png")
        .to_owned();
    let engine = obj
        .get("engine")
        .and_then(Value::as_str)
        .unwrap_or("chromium")
        .to_owned();
    let image_has_speed = obj
        .get("image")
        .and_then(|v| v.as_object())
        .is_some_and(|v| v.contains_key("optimize_for_speed"));
    if profile == "preview"
        && matches!(output.as_str(), "png" | "webp")
        && engine == "chromium"
        && !deterministic
        && !image_has_speed
    {
        obj.entry("image")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(image) = obj.get_mut("image").and_then(Value::as_object_mut) {
            image.insert("optimize_for_speed".into(), Value::Bool(true));
        }
    }
}

fn validate_http_url(value: &str) -> Result<(), ContractError> {
    let parsed =
        Url::parse(value).map_err(|_| ContractError("URL must use http or https".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return err("URL must use http or https");
    }
    Ok(())
}

fn has_duplicates<T: Eq + std::hash::Hash>(values: impl IntoIterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    values.into_iter().any(|v| !seen.insert(v))
}

fn validate_lengths(request: &RenderRequest) -> Result<(), ContractError> {
    for source in [&request.html, &request.markdown].into_iter().flatten() {
        if source.len() > MAX_SOURCE_BYTES {
            return err("HTML and Markdown input may not exceed 5242880 bytes");
        }
    }
    if let Some(css) = &request.custom_css {
        if css.len() > MAX_CUSTOM_CSS_BYTES {
            return err("custom_css may not exceed 65536 UTF-8 bytes");
        }
    }
    if request.actions.len() > MAX_ACTIONS {
        return err("actions may contain at most 32 entries");
    }
    if request.network.cookies.len() > MAX_COOKIES {
        return err("cookies may contain at most 64 entries");
    }
    if request.network.block_url_patterns.len() > MAX_BLOCK_PATTERNS {
        return err("block URL patterns may contain at most 64 entries");
    }
    if has_duplicates(request.network.block_url_patterns.iter()) {
        return err("block URL patterns must be unique");
    }
    if request
        .elements
        .as_ref()
        .is_some_and(|v| v.is_empty() || v.len() > MAX_ELEMENT_SELECTORS)
    {
        return err("elements must contain 1 through 32 selectors");
    }
    if let Some(elements) = &request.elements {
        if has_duplicates(elements.iter().map(|v| v.selector.as_str())) {
            return err("elements selectors must be unique");
        }
        if request.output != OutputFormat::Metadata
            && !request
                .side_outputs
                .as_ref()
                .is_some_and(|s| s.contains(&SideOutputFormat::Metadata))
        {
            return err("elements requires primary or side metadata output");
        }
    }
    validate_viewport(&request.viewport)?;
    if let Some(named) = &request.viewports {
        for viewport in named {
            validate_viewport_fields(
                viewport.width,
                viewport.height,
                viewport.device_scale_factor,
            )?;
            validate_name(&viewport.name, "viewports names")?;
        }
    }
    validate_environment(&request.environment)?;
    validate_network(&request.network)?;
    for action in &request.actions {
        validate_action(action)?;
    }
    validate_assertions(&request.assertions)?;
    if let Some(slice) = &request.slices {
        if !(100..=10_000).contains(&slice.height)
            || slice.overlap > 1000
            || slice.overlap >= slice.height
        {
            return err("slice overlap must be smaller than slice height");
        }
    }
    if let Some(video) = &request.video {
        if !(1000..=30_000).contains(&video.duration_ms)
            || !(1..=60).contains(&video.fps)
            || !(1..=100).contains(&video.bitrate_mbps)
            || !(1..=4320).contains(&video.scroll_step)
            || !(50..=2000).contains(&video.scroll_delay_ms)
        {
            return err("video settings are outside their accepted ranges");
        }
    }
    if let Some(clip) = &request.clip {
        if clip.x < 0.0
            || clip.y < 0.0
            || clip.x > 100_000.0
            || clip.y > 100_000.0
            || clip.width <= 0.0
            || clip.height <= 0.0
            || clip.width > 100_000.0
            || clip.height > 100_000.0
        {
            return err("clip dimensions are outside their accepted ranges");
        }
    }
    if let Some(thumbs) = &request.image.thumbnails {
        for thumb in thumbs {
            validate_name(&thumb.name, "thumbnail names")?;
            if thumb.width.is_none() && thumb.height.is_none() {
                return err("thumbnail width or height is required");
            }
            if thumb.width.is_some_and(|v| !(10..=2000).contains(&v))
                || thumb.height.is_some_and(|v| !(10..=2000).contains(&v))
            {
                return err("thumbnail dimensions must be between 10 and 2000");
            }
        }
    }
    if let Some(pdf) = &request.pdf {
        validate_pdf(pdf)?;
    }
    validate_wait(&request.wait_for)?;
    validate_captcha(&request.captcha)?;
    if let Some(key) = &request.cache_key {
        validate_safe_key(key, 128, "cache_key")?;
    }
    if let Some(id) = &request.profile_id {
        if id.is_empty()
            || id.len() > 128
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return err("profile_id must use safe characters");
        }
    }
    Ok(())
}

fn validate_viewport(viewport: &Viewport) -> Result<(), ContractError> {
    validate_viewport_fields(
        viewport.width,
        viewport.height,
        viewport.device_scale_factor,
    )
}
fn validate_viewport_fields(width: u32, height: u32, dsf: f64) -> Result<(), ContractError> {
    if !(1..=65_535).contains(&width)
        || !(1..=65_535).contains(&height)
        || !(0.1..=8.0).contains(&dsf)
    {
        return err("viewport dimensions are outside their accepted ranges");
    }
    Ok(())
}
fn validate_name(value: &str, label: &str) -> Result<(), ContractError> {
    if value.is_empty()
        || value.len() > 32
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return err(format!(
            "{label} use letters, numbers, dash, and underscore"
        ));
    }
    Ok(())
}
fn validate_safe_key(value: &str, max: usize, label: &str) -> Result<(), ContractError> {
    if value.is_empty()
        || value.len() > max
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
    {
        return err(format!("{label} must contain safe characters"));
    }
    Ok(())
}

fn validate_environment(env: &EnvironmentOptions) -> Result<(), ContractError> {
    if let Some(locale) = &env.locale {
        static LOCALE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
            regex::Regex::new(r"^[A-Za-z]{2,8}(?:-[A-Za-z0-9]{1,8})*$").unwrap()
        });
        if locale.len() < 2 || locale.len() > 64 || !LOCALE.is_match(locale) {
            return err("locale must be a BCP 47-style language tag");
        }
    }
    if let Some(tz) = &env.timezone {
        if tz.is_empty() || tz.len() > 64 || tz.parse::<chrono_tz::Tz>().is_err() {
            return err("timezone must be a valid IANA time zone");
        }
    }
    Ok(())
}

fn validate_network(network: &NetworkOptions) -> Result<(), ContractError> {
    if let Some(agent) = &network.user_agent {
        if agent.is_empty() || agent.len() > 1024 {
            return err("user_agent must contain 1 through 1024 characters");
        }
    }
    if let Some(geo) = &network.geolocation {
        if !(-90.0..=90.0).contains(&geo.latitude)
            || !(-180.0..=180.0).contains(&geo.longitude)
            || !(0.0..=100_000.0).contains(&geo.accuracy)
        {
            return err("geolocation is outside its accepted range");
        }
    }
    if let Some(proxy) = &network.proxy {
        if proxy.server.is_empty() || proxy.server.len() > 2048 {
            return err("proxy server must contain 1 through 2048 characters");
        }
        let parsed = Url::parse(&proxy.server)
            .map_err(|_| ContractError("proxy server authority is invalid".into()))?;
        if !matches!(parsed.scheme(), "http" | "https" | "socks4" | "socks5")
            || parsed.host_str().is_none()
            || parsed.username() != ""
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !matches!(parsed.path(), "" | "/")
        {
            return err("proxy server must use http, https, socks4, or socks5");
        }
    }
    for pattern in &network.block_url_patterns {
        if pattern.is_empty() || pattern.len() > 2048 {
            return err("block URL patterns must contain 1 through 2048 characters");
        }
    }
    for cookie in &network.cookies {
        if cookie.name.is_empty() || cookie.name.len() > 256 || cookie.value.len() > 4096 {
            return err("cookie names and values are outside their accepted ranges");
        }
        validate_cookie_domain(&cookie.domain)?;
        if cookie.path.is_empty() || cookie.path.len() > 1024 || !cookie.path.starts_with('/') {
            return err("cookie path must begin with /");
        }
        if !matches!(cookie.same_site.as_str(), "Strict" | "Lax" | "None") {
            return err("cookie same_site must be Strict, Lax, or None");
        }
    }
    Ok(())
}

fn validate_cookie_domain(value: &str) -> Result<(), ContractError> {
    if value.is_empty() || value.len() > 253 {
        return err("cookie domain must be a hostname or IP address");
    }
    let domain = value.strip_prefix('.').unwrap_or(value);
    if domain.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    let valid = domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    });
    if !valid {
        return err("cookie domain must be a hostname or IP address");
    }
    Ok(())
}

fn validate_action(action: &Action) -> Result<(), ContractError> {
    if action
        .selector
        .as_ref()
        .is_some_and(|s| s.len() > MAX_SELECTOR_CHARS || s.is_empty())
    {
        return err("action selectors must contain 1 through 2048 characters");
    }
    if action
        .value
        .as_ref()
        .is_some_and(|v| v.chars().count() > MAX_ACTION_VALUE_CHARS)
    {
        return err("action values are too large");
    }
    if let Some(values) = &action.values {
        if values.is_empty()
            || values.len() > 32
            || values
                .iter()
                .any(|v| v.chars().count() > MAX_ACTION_VALUE_CHARS)
        {
            return err("select values may not exceed 16384 characters");
        }
    }
    if action.timeout_ms == 0 || action.timeout_ms > 30_000 || action.delay_ms > 15_000 {
        return err("action timeout and delay are outside their accepted ranges");
    }
    let selector_actions = matches!(
        action.action_type,
        ActionType::Click
            | ActionType::Hover
            | ActionType::Fill
            | ActionType::Select
            | ActionType::Hide
    );
    if selector_actions && action.selector.is_none() {
        return err(format!("{} action requires selector", action.action_type));
    }
    if action.action_type == ActionType::Fill && action.value.is_none() {
        return err("fill action requires value");
    }
    if action.action_type == ActionType::Press && action.key.is_none() {
        return err("press action requires key");
    }
    if action.action_type == ActionType::Select
        && action.values.as_ref().is_none_or(|v| v.is_empty())
    {
        return err("select action requires values");
    }
    if action.action_type == ActionType::Scroll
        && action.selector.is_none()
        && action.x.is_none()
        && action.y.is_none()
    {
        return err("scroll action requires selector, x, or y");
    }
    if action.action_type == ActionType::Wait
        && action.selector.is_none()
        && action.value.is_none()
        && action.delay_ms == 0
    {
        return err("wait action requires selector, text value, or delay_ms");
    }
    if action.action_type == ActionType::Javascript && action.value.is_none() {
        return err("javascript action requires value");
    }
    Ok(())
}

fn validate_assertions(assertions: &AssertionOptions) -> Result<(), ContractError> {
    for values in [
        &assertions.content_includes,
        &assertions.content_excludes,
        &assertions.request_failures,
    ] {
        if values.len() > MAX_ASSERTIONS || values.iter().any(|v| v.is_empty() || v.len() > 4096) {
            return err("assertions must contain 1 through 4096 characters");
        }
        if has_duplicates(values.iter()) {
            return err("assertions must be unique");
        }
    }
    Ok(())
}

fn validate_pdf(pdf: &PdfOptions) -> Result<(), ContractError> {
    for value in [
        pdf.margins.top,
        pdf.margins.right,
        pdf.margins.bottom,
        pdf.margins.left,
    ] {
        if !(0.0..=4.0).contains(&value) {
            return err("PDF margins must be between 0 and 4 inches");
        }
    }
    if let Some(ranges) = &pdf.page_ranges {
        static RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
            regex::Regex::new(r"^\s*\d+(?:\s*-\s*\d+)?(?:\s*,\s*\d+(?:\s*-\s*\d+)?)*\s*$").unwrap()
        });
        if ranges.len() > 256 || !RE.is_match(ranges) {
            return err("page_ranges must contain ascending positive pages");
        }
        let mut ranges_vec = Vec::new();
        for item in ranges.split(',') {
            let mut parts = item
                .splitn(2, '-')
                .map(|p| p.trim().parse::<u32>().unwrap_or(0));
            let start = parts.next().unwrap_or(0);
            let end = parts.next().unwrap_or(start);
            if start < 1 || end < start {
                return err("page_ranges must contain ascending positive pages");
            }
            ranges_vec.push((start, end));
        }
        ranges_vec.sort_unstable();
        let mut selected = 0u32;
        let mut merged: Vec<(u32, u32)> = Vec::new();
        for r in ranges_vec {
            if let Some(last) = merged.last_mut()
                && r.0 <= last.1 + 1
            {
                last.1 = last.1.max(r.1);
            } else {
                merged.push(r);
            }
        }
        for (a, b) in merged {
            selected += b - a + 1;
        }
        if selected > MAX_PDF_PAGES {
            return err("page_ranges may select at most 50 pages");
        }
    }
    if pdf.mode == PdfMode::Print {
        let (mut width, mut height) = paper_inches(pdf.paper_size);
        if pdf.orientation == Orientation::Landscape {
            std::mem::swap(&mut width, &mut height);
        }
        if pdf.margins.left + pdf.margins.right >= width {
            return err("horizontal margins must leave printable page width");
        }
        if pdf.margins.top + pdf.margins.bottom >= height {
            return err("vertical margins must leave printable page height");
        }
    }
    Ok(())
}

pub fn paper_inches(size: PaperSize) -> (f64, f64) {
    match size {
        PaperSize::A0 => (33.1, 46.8),
        PaperSize::A1 => (23.4, 33.1),
        PaperSize::A2 => (16.5, 23.4),
        PaperSize::A3 => (11.7, 16.5),
        PaperSize::A4 => (8.27, 11.69),
        PaperSize::A5 => (5.83, 8.27),
        PaperSize::A6 => (4.13, 5.83),
        PaperSize::Legal => (8.5, 14.0),
        PaperSize::Letter => (8.5, 11.0),
        PaperSize::Tabloid => (11.0, 17.0),
    }
}

fn validate_wait(wait: &WaitOptions) -> Result<(), ContractError> {
    if wait
        .selector
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.len() > MAX_SELECTOR_CHARS)
    {
        return err("wait selector must contain 1 through 2048 characters");
    }
    if wait
        .text
        .as_ref()
        .is_some_and(|s| s.is_empty() || s.len() > MAX_WAIT_TEXT_CHARS)
    {
        return err("wait text must contain 1 through 4096 characters");
    }
    if wait.selector.is_none() && wait.selector_state != WaitSelectorState::Visible {
        return err("selector_state requires wait_for.selector");
    }
    if wait.delay_ms > 15_000 || wait.timeout_ms == 0 || wait.timeout_ms > 30_000 {
        return err("wait timeout and delay are outside their accepted ranges");
    }
    Ok(())
}

fn validate_captcha(captcha: &CaptchaOptions) -> Result<(), ContractError> {
    if let Some(solver) = &captcha.solver {
        if solver.is_empty()
            || solver.len() > 64
            || !solver
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return err("captcha.solver must use safe characters");
        }
        if captcha.action != CaptchaAction::External {
            return err("captcha.solver requires action=external");
        }
    }
    if !(1000..=300_000).contains(&captcha.timeout_ms) {
        return err("captcha timeout is outside its accepted range");
    }
    Ok(())
}

fn validate_headers(headers: &Map<String, Value>) -> Result<(), ContractError> {
    if headers.len() > MAX_HEADERS {
        return err("headers may contain at most 32 entries");
    }
    static HEADER_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$").unwrap()
    });
    const BLOCKED: &[&str] = &[
        "connection",
        "content-length",
        "forwarded",
        "host",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    let mut total = 0usize;
    let mut seen = HashSet::new();
    for (name, value) in headers {
        let Some(value) = value.as_str() else {
            return err("header values must be strings");
        };
        let lowered = name.to_ascii_lowercase();
        if name.is_empty() || name.len() > MAX_HEADER_NAME_BYTES || !HEADER_RE.is_match(name) {
            return err("header names must use HTTP token characters");
        }
        if !seen.insert(lowered.clone()) {
            return err("header names must be unique case-insensitively");
        }
        if BLOCKED.contains(&lowered.as_str())
            || lowered.starts_with("proxy-")
            || lowered.starts_with("sec-")
            || lowered.starts_with("x-forwarded-")
        {
            return err(format!("header {name:?} is managed by ViperCapture"));
        }
        if value.len() > MAX_HEADER_VALUE_BYTES
            || value.chars().any(|c| (c as u32) < 32 || c == '\x7f')
        {
            return err("individual header values may not exceed 4096 bytes or contain controls");
        }
        total += name.len() + value.len() + 4;
    }
    if total > MAX_HEADER_BYTES {
        return err("serialized headers may not exceed 16384 bytes");
    }
    Ok(())
}

fn remove_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let keys: Vec<String> = map
                .iter()
                .filter_map(|(k, v)| if v.is_null() { Some(k.clone()) } else { None })
                .collect();
            for key in keys {
                map.remove(&key);
            }
            for value in map.values_mut() {
                remove_nulls(value);
            }
        }
        Value::Array(items) => {
            for item in items {
                remove_nulls(item);
            }
        }
        _ => {}
    }
}

pub fn canonical_render_document(request: &RenderRequest, exclude_none: bool) -> Value {
    let mut document = serde_json::to_value(request).unwrap_or(Value::Null);
    if exclude_none {
        remove_nulls(&mut document);
    }
    if let Some(obj) = document.as_object_mut() {
        if obj.get("elements").is_some_and(Value::is_null) {
            obj.remove("elements");
        }
        if obj.get("side_outputs").is_some_and(Value::is_null) {
            obj.remove("side_outputs");
        }
        if let Some(image) = obj.get_mut("image").and_then(Value::as_object_mut) {
            if image.get("thumbnails").is_some_and(Value::is_null) {
                image.remove("thumbnails");
            }
        }
        if let Some(environment) = obj.get_mut("environment").and_then(Value::as_object_mut) {
            if environment.get("media").is_some_and(Value::is_null) {
                environment.remove("media");
            }
        }
        if obj.get("cache_key").is_some_and(Value::is_null) {
            obj.remove("cache_key");
        }
        if obj.get("profile").and_then(Value::as_str) == Some("preview") {
            obj.remove("profile");
        }
        if let Some(wait) = obj.get_mut("wait_for").and_then(Value::as_object_mut) {
            if wait.get("selector_state").and_then(Value::as_str) == Some("visible") {
                wait.remove("selector_state");
            }
            if wait.get("images").and_then(Value::as_bool) == Some(false) {
                wait.remove("images");
            }
        }
        if let Some(pdf) = obj.get_mut("pdf").and_then(Value::as_object_mut) {
            if pdf.get("tagged").is_some_and(Value::is_null) {
                pdf.remove("tagged");
            }
        }
        if let Some(network) = obj.get_mut("network").and_then(Value::as_object_mut) {
            if network.get("java_script_enabled").and_then(Value::as_bool) == Some(true) {
                network.remove("java_script_enabled");
            }
        }
    }
    document
}

pub fn canonical_json_string(value: &Value) -> String {
    fn write(value: &Value, out: &mut String) {
        match value {
            Value::Null => out.push_str("null"),
            Value::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
            Value::Number(v) => out.push_str(&v.to_string()),
            Value::String(v) => out.push_str(&serde_json::to_string(v).unwrap_or_default()),
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            Value::Object(map) => {
                out.push('{');
                let mut keys: Vec<_> = map.keys().collect();
                keys.sort();
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(key).unwrap_or_default());
                    out.push(':');
                    write(&map[key], out);
                }
                out.push('}');
            }
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

pub fn header_map(headers: &Map<String, Value>) -> std::collections::HashMap<String, String> {
    headers
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
        .collect()
}

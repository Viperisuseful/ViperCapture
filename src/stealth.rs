//! Browser stealth: a faithful port of the playwright-stealth evasion
//! combination logic, embedding the upstream evasion scripts.

const UTILS: &str = include_str!("../assets/stealth/utils.js");
const MAGIC_ARRAYS: &str = include_str!("../assets/stealth/generate.magic.arrays.js");
const CHROME_APP: &str = include_str!("../assets/stealth/evasions/chrome.app.js");
const CHROME_CSI: &str = include_str!("../assets/stealth/evasions/chrome.csi.js");
const CHROME_HAIRLINE: &str = include_str!("../assets/stealth/evasions/chrome.hairline.js");
const CHROME_LOAD_TIMES: &str = include_str!("../assets/stealth/evasions/chrome.load.times.js");
#[allow(dead_code)]
const CHROME_RUNTIME: &str = include_str!("../assets/stealth/evasions/chrome.runtime.js");
const ERROR_PROTOTYPE: &str = include_str!("../assets/stealth/evasions/error.prototype.js");
const IFRAME_CONTENT_WINDOW: &str =
    include_str!("../assets/stealth/evasions/iframe.contentWindow.js");
const MEDIA_CODECS: &str = include_str!("../assets/stealth/evasions/media.codecs.js");
#[allow(dead_code)]
const NAV_HW_CONCURRENCY: &str =
    include_str!("../assets/stealth/evasions/navigator.hardwareConcurrency.js");
const NAV_LANGUAGES: &str = include_str!("../assets/stealth/evasions/navigator.languages.js");
const NAV_PERMISSIONS: &str = include_str!("../assets/stealth/evasions/navigator.permissions.js");
const NAV_PLATFORM: &str = include_str!("../assets/stealth/evasions/navigator.platform.js");
const NAV_PLUGINS: &str = include_str!("../assets/stealth/evasions/navigator.plugins.js");
const NAV_USER_AGENT: &str = include_str!("../assets/stealth/evasions/navigator.userAgent.js");
const NAV_USER_AGENT_DATA: &str =
    include_str!("../assets/stealth/evasions/navigator.userAgentData.js");
const NAV_VENDOR: &str = include_str!("../assets/stealth/evasions/navigator.vendor.js");
const NAV_WEBDRIVER: &str = include_str!("../assets/stealth/evasions/navigator.webdriver.js");

pub struct StealthConfig {
    pub languages: (String, String),
    pub platform: Option<String>,
    pub user_agent: Option<String>,
}

/// Build the stealth init script the same way playwright-stealth does for
/// ViperCapture's configuration: chrome_runtime, sec_ch_ua and webgl_vendor
/// disabled, everything else enabled, init-scripts-only mode.
pub fn stealth_script(config: &StealthConfig) -> String {
    let options = serde_json::json!({
        "navigator_hardware_concurrency": true,
        "navigator_languages_override": [config.languages.0, config.languages.1],
        "navigator_platform": config.platform,
        "navigator_user_agent": config.user_agent,
        "navigator_vendor": serde_json::Value::Null,
        "webgl_renderer": "Intel Iris OpenGL Engine",
        "webgl_vendor": "Intel Inc.",
        "script_logging": false,
    });
    let mut body = String::new();
    body.push_str(&format!(
        "const opts = {};\n",
        serde_json::to_string(&options).unwrap_or_default()
    ));
    body.push_str(UTILS);
    body.push('\n');
    body.push_str(MAGIC_ARRAYS);
    body.push('\n');
    // Matches playwright-stealth 2.x exactly: chrome_runtime, sec_ch_ua,
    // webgl_vendor and the dead hardwareConcurrency evasion are not emitted.
    for script in [
        CHROME_APP,
        CHROME_CSI,
        CHROME_HAIRLINE,
        CHROME_LOAD_TIMES,
        IFRAME_CONTENT_WINDOW,
        MEDIA_CODECS,
        NAV_LANGUAGES,
        NAV_PERMISSIONS,
        NAV_PLATFORM,
        NAV_PLUGINS,
        NAV_USER_AGENT,
        NAV_USER_AGENT_DATA,
        NAV_VENDOR,
        NAV_WEBDRIVER,
        ERROR_PROTOTYPE,
    ] {
        body.push_str(script);
        body.push('\n');
    }
    format!("(() => {{\n{body}\n}})();")
}

/// Derive per-request stealth overrides the same way the Python service does.
pub fn stealth_config(
    locale: Option<&str>,
    user_agent: Option<&str>,
    device: &crate::contract::DevicePreset,
) -> StealthConfig {
    let locale = locale.unwrap_or("en-US");
    let base = locale.split('-').next().unwrap_or(locale).to_string();
    let ua_lower = user_agent.unwrap_or("").to_lowercase();
    let platform = if ua_lower.contains("windows") {
        "Win32"
    } else if ua_lower.contains("iphone") || *device == crate::contract::DevicePreset::Iphone14 {
        "iPhone"
    } else if ua_lower.contains("macintosh") || *device == crate::contract::DevicePreset::Ipad {
        "MacIntel"
    } else if ua_lower.contains("android") || *device == crate::contract::DevicePreset::Pixel7 {
        "Linux armv8l"
    } else if cfg!(target_os = "windows") {
        "Win32"
    } else if cfg!(target_os = "macos") {
        "MacIntel"
    } else {
        "Linux x86_64"
    };
    StealthConfig {
        languages: (locale.to_string(), base),
        platform: Some(platform.to_string()),
        user_agent: user_agent.map(|ua| ua.to_string()),
    }
}

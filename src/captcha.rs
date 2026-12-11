//! CAPTCHA challenge detection and handling.
//!
//! The detection script and provider database are a direct port of the Python
//! implementation. External solver integration is configured with
//! VIPERCAPTURE_CAPTCHA_HANDLER_COMMAND: the command receives the challenge
//! JSON on stdin and must exit 0 after clearing the challenge, replacing the
//! Python-only module hook.

use crate::contract::{CaptchaAction, RenderRequest};
use crate::error::{RenderError, RenderResult};
use playwright_rs::protocol::Page;
use serde_json::{Value, json};

pub const DETECT_CHALLENGE_SCRIPT: &str = r##"({ status }) => {
    const visible = (element) => {
        const style = getComputedStyle(element);
        const rect = element.getBoundingClientRect();
        return style.display !== "none" && style.visibility !== "hidden" &&
            Number(style.opacity) > 0 && rect.width > 0 && rect.height > 0;
    };
    const obstruction = (element) => {
        const rect = element.getBoundingClientRect();
        const viewportArea = Math.max(1, innerWidth * innerHeight);
        const area = Math.max(0, rect.width) * Math.max(0, rect.height);
        const coversCenter = rect.left <= innerWidth / 2 && rect.right >= innerWidth / 2 &&
            rect.top <= innerHeight / 2 && rect.bottom >= innerHeight / 2;
        const ratio = area / viewportArea;
        return ratio >= 0.25 || (coversCenter && ratio >= 0.10);
    };
    const roots = [document];
    for (let index = 0; index < roots.length && roots.length < 256; index += 1) {
        for (const element of roots[index].querySelectorAll("*")) {
            if (element.shadowRoot && roots.length < 256) roots.push(element.shadowRoot);
        }
    }
    const query = (selectors) => selectors.flatMap((selector) =>
        roots.flatMap((root) => [...root.querySelectorAll(selector)]).filter(visible));
    const providers = {
        cloudflare: {
            widgets: [".cf-turnstile", "iframe[src*='challenges.cloudflare.com']"],
            blocking: ["#challenge-stage", "#challenge-running", "#challenge-form",
                "iframe[src*='/cdn-cgi/challenge-platform/']"]
        },
        recaptcha: {
            widgets: [".g-recaptcha", "[data-sitekey][data-callback]",
                "iframe[src*='google.com/recaptcha']", "iframe[src*='recaptcha.net/recaptcha']"],
            blocking: ["iframe[src*='/recaptcha/api2/bframe']", "iframe[src*='/recaptcha/enterprise/bframe']"]
        },
        hcaptcha: {
            widgets: [".h-captcha", "iframe[src*='hcaptcha.com/captcha']"],
            blocking: ["iframe[src*='newassets.hcaptcha.com/captcha']"]
        },
        funcaptcha: {
            widgets: [".arkose", "[data-pkey]", "iframe[src*='arkoselabs.com']",
                "iframe[src*='funcaptcha.com']"],
            blocking: ["iframe[src*='/fc/gc/']"]
        },
        datadome: {
            widgets: ["iframe[src*='captcha-delivery.com']", "#datadome-captcha"],
            blocking: ["iframe[src*='geo.captcha-delivery.com']"]
        },
        aws_waf: {
            widgets: ["#aws-waf-captcha-container", "[data-aws-waf-captcha]",
                "script[src*='awswaf.com']"],
            blocking: ["iframe[src*='awswaf.com']"]
        },
        geetest: {
            widgets: [".geetest_holder", ".geetest_panel", "[class*='geetest_']"],
            blocking: [".geetest_panel"]
        },
        friendlycaptcha: {
            widgets: [".frc-captcha", "[data-sitekey][class*='frc-']"],
            blocking: []
        },
        mtcaptcha: {
            widgets: [".mtcaptcha", "iframe[src*='mtcaptcha.com']"],
            blocking: []
        },
        imperva: {
            widgets: ["iframe[src*='incapsula.com']", "iframe[src*='_Incapsula_Resource']"],
            blocking: ["#incapsula-incident-id", "iframe[src*='incapsula.com']"]
        },
        perimeterx: {
            widgets: ["#px-captcha", "iframe[src*='perimeterx.net']", "iframe[src*='humansecurity.com']"],
            blocking: ["#px-captcha"]
        }
    };
    const title = (document.title || "").toLowerCase();
    const bodyText = (document.body?.innerText || "").slice(0, 30000).toLowerCase();
    const challengePhrases = [
        "checking your browser", "verify you are human", "verification required",
        "complete the security check", "performing security verification",
        "unusual traffic", "attention required", "security challenge",
        "prove you are human", "confirm you are human", "bot verification",
        "press and hold", "slide to verify"
    ];
    const challengeText = challengePhrases.some((phrase) => title.includes(phrase)) ||
        (bodyText.length <= 5000 && challengePhrases.some((phrase) => bodyText.includes(phrase)));
    const signals = [];
    let widgetMatch = null;
    let blockingMatch = null;
    for (const [name, selectors] of Object.entries(providers)) {
        const widgets = query(selectors.widgets);
        const blocking = query(selectors.blocking);
        if (!widgets.length && !blocking.length) continue;
        const elements = [...widgets, ...blocking];
        const obstructed = elements.some(obstruction);
        const match = {name, elements, widgets, blocking, obstructed};
        if (blocking.length || obstructed) {
            blockingMatch = match;
            break;
        }
        if (!widgetMatch) widgetMatch = match;
    }
    const match = blockingMatch || widgetMatch;
    const provider = match?.name || null;
    const elements = match?.elements || [];
    const hasBlockingElement = Boolean(match?.blocking.length);
    const hasObstruction = Boolean(match?.obstructed);
    if (match?.widgets.length) signals.push("provider_widget");
    if (hasBlockingElement) signals.push("challenge_form");
    if (hasObstruction) signals.push("viewport_obstruction");
    if (status === 429) signals.push("main_response_429");
    else if ([401, 403, 503].includes(status)) signals.push(`main_response_${status}`);
    if (challengeText) signals.push("challenge_copy");
    const current = location.href.toLowerCase();
    const challengeUrl = /captcha|challenge|verify/.test(current);
    if (challengeUrl) signals.push("challenge_url");

    let kind = null;
    const blockingSignal = hasBlockingElement || hasObstruction || challengeText ||
        (challengeUrl && [401, 403, 429, 503].includes(status));
    if (status === 429 && blockingSignal) kind = "rate_limited";
    else if ([401, 403, 503].includes(status) && blockingSignal) kind = "access_denied";
    else if (blockingSignal) kind = "blocking_interstitial";
    else if (provider) kind = "embedded_widget";
    if (!kind) return null;

    let sitekey = null;
    for (const element of elements) {
        sitekey = element.getAttribute("data-sitekey") || element.getAttribute("data-pkey");
        if (sitekey) break;
        const src = element.getAttribute("src");
        if (!src) continue;
        try {
            const url = new URL(src, location.href);
            sitekey = url.searchParams.get("k") || url.searchParams.get("sitekey") ||
                url.searchParams.get("public_key");
            if (sitekey) break;
        } catch {}
    }
    const confidence = kind === "embedded_widget" ? 0.72 :
        (provider && signals.length >= 2 ? 0.98 : 0.88);
    return {provider: provider || "unknown", kind, confidence, signals,
        ...(sitekey ? {sitekey} : {})};
}"##;

pub async fn detect_challenge(
    page: &Page,
    navigation_status: Option<u16>,
) -> RenderResult<Option<Value>> {
    let arg = json!({"status": navigation_status});
    let result: Value = page
        .evaluate(DETECT_CHALLENGE_SCRIPT, Some(&arg))
        .await
        .map_err(|e| RenderError::internal(format!("challenge detection failed: {e}")))?;
    if result.is_null() {
        Ok(None)
    } else {
        Ok(Some(result))
    }
}

fn provider_label(provider: &str) -> String {
    match provider {
        "cloudflare" => "Cloudflare".into(),
        "recaptcha" => "Google reCAPTCHA".into(),
        "hcaptcha" => "hCaptcha".into(),
        "funcaptcha" => "Arkose Labs".into(),
        "datadome" => "DataDome".into(),
        "aws_waf" => "AWS WAF".into(),
        "geetest" => "GeeTest".into(),
        "friendlycaptcha" => "Friendly Captcha".into(),
        "mtcaptcha" => "MTCaptcha".into(),
        "imperva" => "Imperva".into(),
        "perimeterx" => "HUMAN/PerimeterX".into(),
        "unknown" => "A page-level".into(),
        other => other.replace('_', " "),
    }
}

pub async fn handle_challenge(
    page: &Page,
    request: &RenderRequest,
    navigation_status: Option<u16>,
    handler_command: Option<&str>,
) -> RenderResult<()> {
    let Some(challenge) = detect_challenge(page, navigation_status).await? else {
        return Ok(());
    };
    if challenge.get("kind").and_then(Value::as_str) == Some("embedded_widget") {
        return Ok(());
    }
    let action = &request.captcha.action;
    if *action == CaptchaAction::Capture || request.proceed_on_captcha {
        return Ok(());
    }
    if *action == CaptchaAction::External {
        let Some(command) = handler_command else {
            return Err(RenderError::new(
                "captcha_handler_unavailable",
                "No external CAPTCHA handler is configured.",
                503,
                false,
            )
            .details(challenge));
        };
        let timeout = std::time::Duration::from_millis(request.captcha.timeout_ms as u64);
        let payload = serde_json::to_vec(&challenge).unwrap_or_default();
        let command = command.to_string();
        let outcome = tokio::time::timeout(timeout, async move {
            let mut parts = command.split_whitespace();
            let program = parts.next().unwrap_or("");
            // kill_on_drop: when the timeout fires this future is dropped and
            // the handler process is killed instead of outliving the render.
            let mut child = match tokio::process::Command::new(program)
                .args(parts)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
            {
                Ok(child) => child,
                Err(_) => return Some(false),
            };
            if let Some(mut stdin) = child.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(&payload).await;
                drop(stdin);
            }
            child.wait().await.map(|status| status.success()).ok()
        })
        .await;
        let cleared = matches!(outcome, Ok(Some(true)));
        if outcome.is_err() {
            return Err(RenderError::new(
                "captcha_handler_timeout",
                "The configured CAPTCHA handler timed out.",
                504,
                true,
            )
            .details(challenge));
        }
        if cleared {
            let remaining = detect_challenge(page, None).await?;
            if remaining
                .as_ref()
                .is_none_or(|c| c.get("kind").and_then(Value::as_str) == Some("embedded_widget"))
            {
                return Ok(());
            }
        }
        return Err(RenderError::new(
            "captcha_handler_failed",
            "The configured CAPTCHA handler did not clear the challenge.",
            409,
            false,
        )
        .details(challenge));
    }
    let provider = challenge
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    Err(RenderError::new(
        "captcha_detected",
        format!("{} challenge blocked the page.", provider_label(provider)),
        409,
        false,
    )
    .details(challenge))
}

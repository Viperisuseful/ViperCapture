use crate::contract::{RenderRequest, canonical_json_string, canonical_render_document};
use crate::error::{RenderError, RenderResult};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;
pub const SIGNED_URL_VERSION: &str = "v1";
pub const MAX_SIGNED_URL_TTL_SECONDS: u64 = 7 * 24 * 60 * 60;
pub const MAX_SIGNED_URL_PAYLOAD_CHARS: usize = 32 * 1024;

pub fn encode_render_request(request: &RenderRequest) -> String {
    let document = canonical_render_document(request, true);
    let body = canonical_json_string(&document);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(body.as_bytes())
}
pub fn decode_render_request(payload: &str) -> RenderResult<RenderRequest> {
    if payload.is_empty() || payload.len() > MAX_SIGNED_URL_PAYLOAD_CHARS {
        return Err(RenderError::new(
            "signed_url_invalid",
            "The signed render payload is invalid.",
            400,
            false,
        ));
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| {
            RenderError::new(
                "signed_url_invalid",
                "The signed render payload is invalid.",
                400,
                false,
            )
        })?;
    let document: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
        RenderError::new(
            "signed_url_invalid",
            "The signed render payload is invalid.",
            400,
            false,
        )
    })?;
    RenderRequest::validate_value(document).map_err(|_| {
        RenderError::new(
            "signed_url_invalid",
            "The signed render payload is invalid.",
            400,
            false,
        )
    })
}
pub fn signature_for(payload: &str, expires: u64, secret: &str) -> String {
    let message = format!("{SIGNED_URL_VERSION}\n{expires}\n{payload}");
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts arbitrary keys");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}
pub fn sign_render_request(
    request: &RenderRequest,
    secret: &str,
    ttl_seconds: u64,
    now: Option<u64>,
) -> Result<(String, u64, String), String> {
    if secret.is_empty() {
        return Err("a signing secret is required".into());
    }
    if ttl_seconds < 1 || ttl_seconds > MAX_SIGNED_URL_TTL_SECONDS {
        return Err(format!(
            "ttl_seconds must be between 1 and {MAX_SIGNED_URL_TTL_SECONDS}"
        ));
    }
    let payload = encode_render_request(request);
    if payload.len() > MAX_SIGNED_URL_PAYLOAD_CHARS {
        return Err("the render request is too large for a signed URL; use POST /v1/render".into());
    }
    let current = now.unwrap_or_else(|| chrono::Utc::now().timestamp().max(0) as u64);
    let expires = current + ttl_seconds;
    let signature = signature_for(&payload, expires, secret);
    Ok((payload, expires, signature))
}
pub fn verify_render_request(
    payload: &str,
    expires: u64,
    signature: &str,
    secret: &str,
    now: Option<u64>,
) -> RenderResult<RenderRequest> {
    if secret.is_empty() {
        return Err(RenderError::internal("a signing secret is required"));
    }
    let current = now.unwrap_or_else(|| chrono::Utc::now().timestamp().max(0) as u64);
    if expires < current {
        return Err(RenderError::new(
            "signed_url_expired",
            "The signed render URL has expired.",
            410,
            false,
        ));
    }
    if expires.saturating_sub(current) > MAX_SIGNED_URL_TTL_SECONDS {
        return Err(RenderError::new(
            "signed_url_invalid",
            "The signed render URL expiry exceeds the configured maximum.",
            400,
            false,
        ));
    }
    let expected = signature_for(payload, expires, secret);
    // HMAC equality in constant time. Lowercase exactly mirrors Python because
    // hexadecimal input is case-insensitive in that implementation.
    let supplied = signature.to_ascii_lowercase();
    let mut mac =
        HmacSha256::new_from_slice(supplied.as_bytes()).expect("hmac accepts arbitrary keys");
    mac.update(b"");
    if supplied.len() != expected.len()
        || !constant_time_eq(supplied.as_bytes(), expected.as_bytes())
    {
        return Err(RenderError::new(
            "signed_url_invalid",
            "The signed render URL signature is invalid.",
            401,
            false,
        ));
    }
    decode_render_request(payload)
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

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct RenderError {
    pub code: String,
    pub message: String,
    pub status_code: u16,
    pub retryable: bool,
    pub details: Value,
    pub headers: Vec<(String, String)>,
}

impl RenderError {
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        status_code: u16,
        retryable: bool,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            status_code,
            retryable,
            details: json!({}),
            headers: Vec::new(),
        }
    }
    pub fn details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
    pub fn contract(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message, 422, false)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        // Raw SQLite and I/O error strings are operator detail, not client
        // detail: Python logged the exception and answered with the generic
        // internal_error document. The message is kept server-side only.
        tracing::error!("internal error: {}", message.into());
        Self::new(
            "internal_error",
            "The render could not be completed.",
            500,
            true,
        )
    }
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for RenderError {}

pub type RenderResult<T> = Result<T, RenderError>;

pub fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

pub fn reserved_request_id(value: &str) -> bool {
    value.starts_with("_project-")
        && value
            .as_bytes()
            .get(9..33)
            .is_some_and(|s| s.iter().all(|b| b.is_ascii_hexdigit()))
        && value.as_bytes().get(33) == Some(&b':')
}

pub fn error_body(
    code: &str,
    message: &str,
    request_id: &str,
    retryable: bool,
    details: Value,
) -> Value {
    json!({"error":{"code":code,"message":message,"request_id":request_id,"retryable":retryable,"details":details}})
}

pub fn response_with_request_id(error: &RenderError, request_id: &str) -> Response {
    let status =
        StatusCode::from_u16(error.status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut headers = HeaderMap::new();
    for (name, value) in &error.headers {
        if let (Ok(name), Ok(value)) = (
            name.parse::<axum::http::HeaderName>(),
            value.parse::<HeaderValue>(),
        ) {
            headers.insert(name, value);
        }
    }
    if error.status_code == 401 && !headers.contains_key("www-authenticate") {
        headers.insert(
            "www-authenticate",
            HeaderValue::from_static("Bearer realm=\"ViperCapture\""),
        );
    }
    if let Ok(value) = request_id.parse::<HeaderValue>() {
        headers.insert("x-request-id", value);
    }
    (
        status,
        headers,
        axum::Json(error_body(
            &error.code,
            &error.message,
            request_id,
            error.retryable,
            error.details.clone(),
        )),
    )
        .into_response()
}

impl IntoResponse for RenderError {
    fn into_response(self) -> Response {
        let request_id = Uuid::new_v4().to_string();
        response_with_request_id(&self, &request_id)
    }
}

pub fn validation_error_response(message: &str, request_id: &str) -> Response {
    response_with_request_id(
        &RenderError::new("invalid_request", message, 422, false),
        request_id,
    )
}

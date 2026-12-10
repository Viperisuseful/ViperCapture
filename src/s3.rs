//! S3-compatible artifact store for async job results, ported from the
//! Python implementation: two-phase metadata publication, TTL expiry, and
//! maintenance scanning, with hand-rolled SigV4 signing.

use crate::error::{RenderError, RenderResult};
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

const OWNER_METADATA: &str = "vipercapture-v1";
const MAINTENANCE_PAGE_SIZE: usize = 25;

pub struct S3Config {
    pub bucket: String,
    pub prefix: String,
    pub endpoint_url: Option<String>,
    pub region: String,
    pub addressing_style: String,
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

impl S3Config {
    pub fn from_environment() -> RenderResult<Self> {
        let bucket = std::env::var("VIPERCAPTURE_S3_BUCKET")
            .map_err(|_| RenderError::internal("VIPERCAPTURE_S3_BUCKET is required"))?;
        let access_key = std::env::var("AWS_ACCESS_KEY_ID").map_err(|_| {
            RenderError::internal("AWS_ACCESS_KEY_ID is required for the S3 artifact store")
        })?;
        let secret_key = std::env::var("AWS_SECRET_ACCESS_KEY").map_err(|_| {
            RenderError::internal("AWS_SECRET_ACCESS_KEY is required for the S3 artifact store")
        })?;
        Ok(Self {
            bucket,
            prefix: std::env::var("VIPERCAPTURE_S3_PREFIX")
                .unwrap_or_else(|_| "vipercapture".into())
                .trim_matches('/')
                .to_string(),
            endpoint_url: std::env::var("VIPERCAPTURE_S3_ENDPOINT_URL")
                .ok()
                .filter(|v| !v.is_empty()),
            region: std::env::var("VIPERCAPTURE_S3_REGION")
                .or_else(|_| std::env::var("AWS_REGION"))
                .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
                .unwrap_or_else(|_| "us-east-1".into()),
            addressing_style: std::env::var("VIPERCAPTURE_S3_ADDRESSING_STYLE")
                .unwrap_or_else(|_| "auto".into()),
            access_key,
            secret_key,
            session_token: std::env::var("AWS_SESSION_TOKEN")
                .ok()
                .filter(|v| !v.is_empty()),
        })
    }
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hmac_sha256(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
            || (byte == b'/' && !encode_slash);
        if unreserved {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub struct S3Client {
    config: S3Config,
    http: reqwest::Client,
    base: String,
    path_style: bool,
}

impl S3Client {
    pub fn new(config: S3Config) -> Self {
        let (base, path_style) = if let Some(endpoint) = &config.endpoint_url {
            let base = endpoint.trim_end_matches('/').to_string();
            let style = match config.addressing_style.as_str() {
                "path" => true,
                "virtual" => false,
                _ => true, // auto: custom endpoints default to path-style
            };
            (base, style)
        } else {
            let base = format!("https://s3.{}.amazonaws.com", config.region);
            (base, config.addressing_style == "path")
        };
        Self {
            config,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            base,
            path_style,
        }
    }

    fn url_and_host(&self, key: Option<&str>) -> (String, String) {
        let bucket = &self.config.bucket;
        if self.path_style {
            let path = match key {
                Some(k) if !k.is_empty() => format!("/{bucket}/{}", uri_encode(k, false)),
                _ => format!("/{bucket}"),
            };
            let host = self
                .base
                .trim_start_matches("http://")
                .trim_start_matches("https://")
                .split('/')
                .next()
                .unwrap_or("")
                .to_string();
            (format!("{}{}", self.base, path), host)
        } else {
            let host = format!(
                "{}.{}",
                bucket,
                self.base
                    .trim_start_matches("http://")
                    .trim_start_matches("https://")
                    .split('/')
                    .next()
                    .unwrap_or("")
            );
            let scheme = if self.base.starts_with("http://") {
                "http"
            } else {
                "https"
            };
            let path = match key {
                Some(k) if !k.is_empty() => format!("/{}", uri_encode(k, false)),
                _ => "/".to_string(),
            };
            (format!("{scheme}://{host}{path}"), host)
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        method: &str,
        key: Option<&str>,
        query: &[(&str, &str)],
        headers: &[(String, String)],
        body: &[u8],
    ) -> RenderResult<(u16, reqwest::header::HeaderMap, bytes::Bytes)> {
        let (url, host) = self.url_and_host(key);
        let payload_hash = sha256_hex(body);
        let now = time::OffsetDateTime::now_utc();
        let date = format!("{:04}{:02}{:02}", now.year(), now.month() as u8, now.day());
        let amz_date = format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            now.year(),
            now.month() as u8,
            now.day(),
            now.hour(),
            now.minute(),
            now.second()
        );

        let canonical_uri = url::Url::parse(&url)
            .map(|u| u.path().to_string())
            .unwrap_or_else(|_| "/".into());
        let mut query_pairs: Vec<(String, String)> = query
            .iter()
            .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
            .collect();
        query_pairs.sort();
        let canonical_query = query_pairs
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let mut signed_headers: Vec<(String, String)> = vec![
            ("host".into(), host.clone()),
            ("x-amz-content-sha256".into(), payload_hash.clone()),
            ("x-amz-date".into(), amz_date.clone()),
        ];
        if let Some(token) = &self.config.session_token {
            signed_headers.push(("x-amz-security-token".into(), token.clone()));
        }
        for (name, value) in headers {
            signed_headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
        }
        // signed headers built above
        signed_headers.sort();
        signed_headers.dedup_by(|a, b| a.0 == b.0);
        let canonical_headers: String = signed_headers
            .iter()
            .map(|(k, v)| format!("{k}:{v}\n"))
            .collect();
        let signed_names = signed_headers
            .iter()
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>()
            .join(";");

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_names}\n{payload_hash}"
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.config.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            sha256_hex(canonical_request.as_bytes())
        );
        let mut key_material = format!("AWS4{}", self.config.secret_key).into_bytes();
        for part in [
            &date,
            &self.config.region,
            &"s3".to_string(),
            &"aws4_request".to_string(),
        ] {
            key_material = hmac_sha256(&key_material, part);
        }
        let signature = hex::encode(hmac_sha256(&key_material, &string_to_sign));
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_names}, Signature={signature}",
            self.config.access_key
        );

        let mut request = self
            .http
            .request(method.parse().unwrap_or(reqwest::Method::GET), &url)
            .header("x-amz-content-sha256", &payload_hash)
            .header("x-amz-date", &amz_date)
            .header("authorization", authorization)
            .body(body.to_vec());
        if let Some(token) = &self.config.session_token {
            request = request.header("x-amz-security-token", token);
        }
        for (name, value) in headers {
            request = request.header(name.as_str(), value);
        }
        if !query.is_empty() {
            let pairs: Vec<(String, String)> = query
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            request = request.query(&pairs);
        }
        let response = request.send().await.map_err(|e| {
            RenderError::new(
                "artifact_store_unavailable",
                format!("The S3 artifact store is unreachable: {e}"),
                503,
                true,
            )
        })?;
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok((status, response_headers, bytes))
    }

    fn check(&self, operation: &str, status: u16, body: &[u8]) -> RenderResult<()> {
        if (200..300).contains(&status) {
            return Ok(());
        }
        let text = String::from_utf8_lossy(body);
        let code = extract_xml_tag(&text, "Code").unwrap_or_else(|| status.to_string());
        Err(RenderError::new(
            "artifact_store_error",
            format!("S3 {operation} failed with status {status}: {code}"),
            502,
            true,
        ))
    }

    pub async fn head_bucket(&self) -> RenderResult<()> {
        let (status, _, body) = self
            .request("HEAD", None, &[], &Vec::<(String, String)>::new(), &[])
            .await?;
        self.check("head_bucket", status, &body)
    }

    pub async fn put_object(
        &self,
        key: &str,
        body: &[u8],
        content_type: &str,
        metadata: &[(String, String)],
    ) -> RenderResult<()> {
        let mut headers: Vec<(String, String)> =
            vec![("content-type".into(), content_type.to_string())];
        for (name, value) in metadata {
            headers.push((format!("x-amz-meta-{name}"), value.clone()));
        }
        let (status, _, response_body) =
            self.request("PUT", Some(key), &[], &headers, body).await?;
        self.check("put_object", status, &response_body)
    }

    pub async fn copy_object(
        &self,
        key: &str,
        content_type: &str,
        metadata: &[(String, String)],
    ) -> RenderResult<()> {
        let source = if self.path_style {
            format!("/{}/{}", self.config.bucket, uri_encode(key, false))
        } else {
            format!("{}/{}", self.config.bucket, uri_encode(key, false))
        };
        let mut headers: Vec<(String, String)> = vec![
            (
                "x-amz-copy-source".into(),
                source.trim_start_matches('/').to_string(),
            ),
            ("x-amz-metadata-directive".into(), "REPLACE".into()),
            ("content-type".into(), content_type.to_string()),
        ];
        for (name, value) in metadata {
            headers.push((format!("x-amz-meta-{name}"), value.clone()));
        }
        let (status, _, body) = self.request("PUT", Some(key), &[], &headers, &[]).await?;
        self.check("copy_object", status, &body)
    }

    pub async fn head_object(&self, key: &str) -> RenderResult<Option<reqwest::header::HeaderMap>> {
        let (status, headers, body) = self
            .request("HEAD", Some(key), &[], &Vec::<(String, String)>::new(), &[])
            .await?;
        if status == 404 {
            return Ok(None);
        }
        self.check("head_object", status, &body)?;
        Ok(Some(headers))
    }

    pub async fn get_object(
        &self,
        key: &str,
    ) -> RenderResult<Option<(reqwest::header::HeaderMap, bytes::Bytes)>> {
        let (status, headers, body) = self
            .request("GET", Some(key), &[], &Vec::<(String, String)>::new(), &[])
            .await?;
        if status == 404 {
            return Ok(None);
        }
        self.check("get_object", status, &body)?;
        Ok(Some((headers, body)))
    }

    pub async fn delete_object(&self, key: &str) -> RenderResult<()> {
        let (status, _, body) = self
            .request(
                "DELETE",
                Some(key),
                &[],
                &Vec::<(String, String)>::new(),
                &[],
            )
            .await?;
        self.check("delete_object", status, &body)
    }

    pub async fn list_objects(
        &self,
        prefix: &str,
        token: Option<&str>,
    ) -> RenderResult<(Vec<(String, Option<String>)>, Option<String>)> {
        let max_keys = MAINTENANCE_PAGE_SIZE.to_string();
        let mut query: Vec<(&str, &str)> = vec![
            ("list-type", "2"),
            ("prefix", prefix),
            ("max-keys", &max_keys),
        ];
        if let Some(token) = token {
            query.push(("continuation-token", token));
        }
        let (status, _, body) = self
            .request("GET", None, &query, &Vec::<(String, String)>::new(), &[])
            .await?;
        self.check("list_objects_v2", status, &body)?;
        let text = String::from_utf8_lossy(&body);
        let mut entries = Vec::new();
        for block in text.split("<Contents>").skip(1) {
            let key = extract_xml_tag(block, "Key");
            let modified = extract_xml_tag(block, "LastModified");
            if let Some(key) = key {
                entries.push((xml_decode(&key), modified));
            }
        }
        let truncated = extract_xml_tag(&text, "IsTruncated").is_some_and(|v| v == "true");
        let next = if truncated {
            extract_xml_tag(&text, "NextContinuationToken")
        } else {
            None
        };
        Ok((entries, next))
    }
}

fn extract_xml_tag(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].to_string())
}

fn xml_decode(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

pub(crate) fn safe_extension(filename: &str) -> String {
    let suffix = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !suffix.is_empty() && suffix.len() <= 10 && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    {
        format!(".{suffix}")
    } else {
        ".bin".into()
    }
}

fn encode_filename(filename: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(filename.as_bytes())
}

fn decode_filename(value: &str, fallback: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value.as_bytes())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_else(|| fallback.to_string())
}

pub struct StoredArtifact {
    pub key: String,
    pub expires_at: time::OffsetDateTime,
}

pub struct ArtifactBody {
    pub body: bytes::Bytes,
    pub media_type: String,
    pub filename: String,
}

pub struct S3ArtifactStore {
    client: S3Client,
    result_ttl_seconds: i64,
    maintenance_token: std::sync::Mutex<Option<String>>,
}

impl S3ArtifactStore {
    pub fn new(config: S3Config, result_ttl_seconds: i64) -> Self {
        Self {
            client: S3Client::new(config),
            result_ttl_seconds,
            maintenance_token: std::sync::Mutex::new(None),
        }
    }

    pub async fn start(&self) -> RenderResult<()> {
        self.client.head_bucket().await
    }

    pub async fn put(
        &self,
        job_id: &str,
        body: &[u8],
        media_type: &str,
        filename: &str,
    ) -> RenderResult<StoredArtifact> {
        let normalized = uuid::Uuid::parse_str(job_id)
            .map_err(|_| RenderError::internal("job_id must be a UUID"))?
            .to_string();
        let name = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            safe_extension(filename)
        );
        let prefix = &self.client.config.prefix;
        let key = [prefix.as_str(), normalized.as_str(), name.as_str()]
            .iter()
            .filter(|p| !p.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("/");
        let metadata = [
            ("filename".to_string(), encode_filename(filename)),
            ("expires".to_string(), "0".to_string()),
            ("owner".to_string(), OWNER_METADATA.to_string()),
        ];
        if let Err(error) = self
            .client
            .put_object(&key, body, media_type, &metadata)
            .await
        {
            let _ = self.client.delete_object(&key).await;
            return Err(error);
        }
        let ttl = self.result_ttl_seconds;
        let publication = [
            ("filename".to_string(), encode_filename(filename)),
            ("ttl".to_string(), ttl.to_string()),
            ("owner".to_string(), OWNER_METADATA.to_string()),
        ];
        let published = async {
            self.client
                .copy_object(&key, media_type, &publication)
                .await?;
            self.client.head_object(&key).await
        }
        .await;
        let head = match published {
            Ok(Some(head)) => head,
            Ok(None) => {
                let _ = self.client.delete_object(&key).await;
                return Err(RenderError::new(
                    "artifact_store_error",
                    "The artifact vanished after publication.",
                    502,
                    true,
                ));
            }
            Err(error) => {
                let _ = self.client.delete_object(&key).await;
                return Err(error);
            }
        };
        let modified = head
            .get("last-modified")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc2822).ok()
            })
            .unwrap_or_else(time::OffsetDateTime::now_utc);
        Ok(StoredArtifact {
            key,
            expires_at: modified + time::Duration::seconds(self.result_ttl_seconds),
        })
    }

    pub async fn get(&self, key: &str) -> RenderResult<Option<ArtifactBody>> {
        let Some((headers, body)) = self.client.get_object(key).await? else {
            return Ok(None);
        };
        let metadata = |name: &str| {
            headers
                .get(format!("x-amz-meta-{name}"))
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        };
        let ttl: f64 = metadata("ttl").and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let mut expires: f64 = metadata("expires")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);
        if ttl > 0.0 {
            if let Some(modified) = headers
                .get("last-modified")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc2822)
                        .ok()
                })
            {
                expires = (modified + time::Duration::seconds(ttl as i64)).unix_timestamp() as f64;
            }
        }
        let now = time::OffsetDateTime::now_utc().unix_timestamp() as f64;
        if expires == 0.0 || expires <= now {
            let _ = self.delete(key).await;
            return Ok(None);
        }
        let fallback = key.rsplit('/').next().unwrap_or(key).to_string();
        Ok(Some(ArtifactBody {
            body,
            media_type: headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string(),
            filename: metadata("filename")
                .map(|v| decode_filename(&v, &fallback))
                .unwrap_or(fallback),
        }))
    }

    pub async fn delete(&self, key: &str) -> RenderResult<()> {
        self.client.delete_object(key).await
    }

    pub async fn maintain(&self) -> RenderResult<()> {
        let token = self.maintenance_token.lock().ok().and_then(|t| t.clone());
        let prefix = self.client.config.prefix.clone();
        let prefix = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        let (entries, next) = self.client.list_objects(&prefix, token.as_deref()).await?;
        let cutoff =
            time::OffsetDateTime::now_utc() - time::Duration::seconds(self.result_ttl_seconds);
        let now_ts = time::OffsetDateTime::now_utc().unix_timestamp() as f64;
        for (key, modified_text) in entries {
            if !self.owned_key_shape(&key) {
                continue;
            }
            let modified = modified_text.and_then(|v| {
                time::OffsetDateTime::parse(&v, &time::format_description::well_known::Rfc3339).ok()
            });
            if modified.is_some_and(|m| m > cutoff) {
                continue;
            }
            let Some(head) = self.client.head_object(&key).await? else {
                continue;
            };
            let metadata = |name: &str| {
                head.get(format!("x-amz-meta-{name}"))
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.to_string())
            };
            let ttl: f64 = metadata("ttl").and_then(|v| v.parse().ok()).unwrap_or(0.0);
            let mut expires: f64 = metadata("expires")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0);
            if ttl > 0.0 {
                if let Some(m) = modified {
                    expires = (m + time::Duration::seconds(ttl as i64)).unix_timestamp() as f64;
                }
            }
            let owned = metadata("owner").as_deref() == Some(OWNER_METADATA);
            let expired = (expires > 0.0 && expires <= now_ts)
                || (expires == 0.0 && modified.is_some_and(|m| m <= cutoff));
            if owned && expired {
                let _ = self.delete(&key).await;
            }
        }
        if let Ok(mut guard) = self.maintenance_token.lock() {
            *guard = next;
        }
        Ok(())
    }

    fn owned_key_shape(&self, key: &str) -> bool {
        let prefix = &self.client.config.prefix;
        let relative = if prefix.is_empty() {
            key.to_string()
        } else {
            let marker = format!("{prefix}/");
            match key.strip_prefix(&marker) {
                Some(rest) => rest.to_string(),
                None => return false,
            }
        };
        let parts: Vec<&str> = relative.split('/').collect();
        if parts.len() != 2 {
            return false;
        }
        match uuid::Uuid::parse_str(parts[0]) {
            Ok(uuid) if uuid.to_string() != parts[0].to_lowercase() => return false,
            Err(_) => return false,
            _ => {}
        }
        let name = parts[1];
        let Some((hexpart, ext)) = name.split_once('.') else {
            return false;
        };
        hexpart.len() == 32
            && hexpart.chars().all(|c| c.is_ascii_hexdigit())
            && !ext.is_empty()
            && ext.len() <= 10
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    }
}

#[cfg(test)]
mod tests {
    use super::safe_extension;

    #[test]
    fn safe_extension_accepts_common_types() {
        assert_eq!(safe_extension("capture.PNG"), ".png");
        assert_eq!(safe_extension("photo.jpeg"), ".jpeg");
        assert_eq!(safe_extension("archive.webm"), ".webm");
    }

    #[test]
    fn safe_extension_falls_back_for_unsafe_or_missing_suffixes() {
        assert_eq!(safe_extension("no-extension"), ".bin");
        assert_eq!(safe_extension("archive.tar.gz"), ".gz");
        assert_eq!(safe_extension("bad.evil-script"), ".bin");
        assert_eq!(safe_extension("long.abcdefghijklmnop"), ".bin");
        assert_eq!(safe_extension("unicode.\u{e9}\u{e9}"), ".bin");
    }
}

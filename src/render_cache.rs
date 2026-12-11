use crate::contract::{RenderRequest, canonical_json_string, canonical_render_document};
use crate::engine::RenderArtifact;
use crate::error::RenderResult;
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::Mutex;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct RenderCache {
    inner: Arc<RenderCacheInner>,
}
#[derive(Debug)]
struct RenderCacheInner {
    directory: PathBuf,
    ttl: Duration,
    max_entries: usize,
    max_bytes: usize,
    security_namespace: String,
    key: [u8; 32],
    lock: Mutex<()>,
}

pub fn certification_public_key(secret: &str) -> String {
    let seed = Sha256::digest(secret.as_bytes());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&seed);
    let signing = SigningKey::from_bytes(&bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signing.verifying_key().to_bytes())
}

impl RenderCache {
    pub fn start(
        directory: impl Into<PathBuf>,
        ttl_seconds: u64,
        max_entries: usize,
        max_bytes: usize,
        security_namespace: impl Into<String>,
    ) -> RenderResult<Self> {
        let directory = directory.into();
        fs::create_dir_all(&directory).map_err(|e| {
            crate::error::RenderError::internal(format!(
                "render cache directory could not be created: {e}"
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|e| {
                crate::error::RenderError::internal(format!(
                    "render cache permissions could not be set: {e}"
                ))
            })?;
        }
        let key_path = directory.join(".fingerprint-key");
        let key = match fs::read(&key_path) {
            Ok(bytes) if bytes.len() == 32 => {
                let mut key = [0u8; 32];
                key.copy_from_slice(&bytes);
                key
            }
            Ok(_) => {
                return Err(crate::error::RenderError::internal(
                    "render cache key must contain exactly 32 bytes",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut key = [0u8; 32];
                use rand::RngCore;
                rand::rng().fill_bytes(&mut key);
                let temporary =
                    directory.join(format!(".fingerprint-key.{}.tmp", std::process::id()));
                fs::write(&temporary, key).map_err(|e| {
                    crate::error::RenderError::internal(format!(
                        "render cache key could not be written: {e}"
                    ))
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600));
                }
                if let Err(error) = fs::hard_link(&temporary, &key_path) {
                    if error.kind() != std::io::ErrorKind::AlreadyExists {
                        let _ = fs::remove_file(&temporary);
                        return Err(crate::error::RenderError::internal(format!(
                            "render cache key could not be installed: {error}"
                        )));
                    }
                }
                let _ = fs::remove_file(&temporary);
                key
            }
            Err(error) => {
                return Err(crate::error::RenderError::internal(format!(
                    "render cache key could not be read: {error}"
                )));
            }
        };
        let cache = Self {
            inner: Arc::new(RenderCacheInner {
                directory,
                ttl: Duration::from_secs(ttl_seconds.max(1)),
                max_entries: max_entries.max(1),
                max_bytes: max_bytes.max(1),
                security_namespace: security_namespace.into(),
                key,
                lock: Mutex::new(()),
            }),
        };
        cache.trim_sync();
        Ok(cache)
    }

    pub fn key(&self, request: &RenderRequest, namespace: Option<&str>) -> String {
        let mut document = canonical_render_document(request, false);
        if let Some(obj) = document.as_object_mut() {
            obj.insert("cache".into(), Value::Bool(false));
            obj.insert("delivery".into(), serde_json::json!({"webhook_url":null}));
            if request.certification.enabled {
                let secret = std::env::var("VIPERCAPTURE_CERTIFICATION_SECRET").unwrap_or_default();
                obj.insert(
                    "certification_public_key".into(),
                    Value::String(if secret.len() >= 32 {
                        certification_public_key(&secret)
                    } else {
                        "disabled".into()
                    }),
                );
            }
        }
        let canonical = canonical_json_string(&document);
        let mut mac = HmacSha256::new_from_slice(&self.inner.key).expect("32-byte hmac key");
        mac.update(self.inner.security_namespace.as_bytes());
        mac.update(&[0]);
        mac.update(namespace.unwrap_or_default().as_bytes());
        mac.update(&[0]);
        mac.update(canonical.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    fn paths(&self, key: &str) -> (PathBuf, PathBuf) {
        (
            self.inner.directory.join(format!("{key}.bin")),
            self.inner.directory.join(format!("{key}.json")),
        )
    }

    pub async fn get(
        &self,
        request: &RenderRequest,
        namespace: Option<&str>,
    ) -> Option<RenderArtifact> {
        let key = self.key(request, namespace);
        let (body_path, metadata_path) = self.paths(&key);
        let _guard = self.inner.lock.lock().await;
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner_read(&inner, &body_path, &metadata_path))
            .await
            .ok()
            .flatten()
    }

    pub async fn put(
        &self,
        request: &RenderRequest,
        artifact: &RenderArtifact,
        namespace: Option<&str>,
    ) {
        let key = self.key(request, namespace);
        let (body_path, metadata_path) = self.paths(&key);
        let metadata = serde_json::json!({
            "schema_version":1,
            "created_at":chrono::Utc::now().to_rfc3339(),
            "sha256":hex::encode(Sha256::digest(&artifact.body)),
            "media_type":artifact.media_type,
            "filename":artifact.filename,
            "metadata":artifact.metadata,
        });
        let _guard = self.inner.lock.lock().await;
        let inner = self.inner.clone();
        let body = artifact.body.clone();
        let _ = tokio::task::spawn_blocking(move || {
            write_atomic(&body_path, &body).ok()?;
            write_atomic(
                &metadata_path,
                serde_json::to_vec(&metadata).ok()?.as_slice(),
            )
            .ok()?;
            trim_directory(&inner);
            Some(())
        })
        .await;
    }

    fn trim_sync(&self) {
        trim_directory(&self.inner);
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    fs::write(&temporary, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&temporary, path)
}

fn inner_read(
    inner: &RenderCacheInner,
    body_path: &Path,
    metadata_path: &Path,
) -> Option<RenderArtifact> {
    let text = fs::read_to_string(metadata_path).ok()?;
    let document: Value = serde_json::from_str(&text).ok()?;
    let created_text = document.get("created_at")?.as_str()?;
    let created = chrono::DateTime::parse_from_rfc3339(created_text)
        .ok()?
        .with_timezone(&chrono::Utc);
    if chrono::Utc::now()
        .signed_duration_since(created)
        .to_std()
        .ok()?
        > inner.ttl
    {
        let _ = fs::remove_file(body_path);
        let _ = fs::remove_file(metadata_path);
        return None;
    }
    let body = fs::read(body_path).ok()?;
    if hex::encode(Sha256::digest(&body)) != document.get("sha256")?.as_str()? {
        let _ = fs::remove_file(body_path);
        let _ = fs::remove_file(metadata_path);
        return None;
    }
    Some(RenderArtifact {
        body,
        media_type: document.get("media_type")?.as_str()?.to_string(),
        filename: document.get("filename")?.as_str()?.to_string(),
        metadata: document
            .get("metadata")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({})),
    })
}

fn trim_directory(inner: &RenderCacheInner) {
    let Ok(entries) = fs::read_dir(&inner.directory) else {
        return;
    };
    let mut records = Vec::new();
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
            continue;
        };
        if (name.starts_with(".cache-")
            || (name.starts_with(".fingerprint-key.") && name.ends_with(".tmp")))
            && path.is_file()
        {
            let _ = fs::remove_file(&path);
            continue;
        }
        if !name.ends_with(".json") {
            continue;
        }
        let stem = name.trim_end_matches(".json").to_string();
        let body = inner.directory.join(format!("{stem}.bin"));
        let mut remove = !body.exists();
        let mut size = entry.metadata().map(|m| m.len() as usize).unwrap_or(0)
            + body.metadata().map(|m| m.len() as usize).unwrap_or(0);
        let mut modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if !remove {
            if let Ok(text) = fs::read_to_string(&path)
                && let Ok(document) = serde_json::from_str::<Value>(&text)
            {
                if let Some(created_text) = document.get("created_at").and_then(Value::as_str)
                    && let Ok(created) = chrono::DateTime::parse_from_rfc3339(created_text)
                {
                    let created_system = SystemTime::UNIX_EPOCH
                        + Duration::from_secs(created.timestamp().max(0) as u64);
                    modified = modified.max(created_system);
                    remove = now
                        .duration_since(created_system)
                        .map(|age| age > inner.ttl)
                        .unwrap_or(true);
                } else {
                    remove = true;
                }
            } else {
                remove = true;
            }
        }
        if remove {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(&body);
            size = 0;
        }
        if size > 0 {
            records.push((stem, modified, size));
        }
    }
    records.sort_by_key(|(_, modified, _)| *modified);
    while records.len() > inner.max_entries {
        if let Some((stem, _, _)) = records.first().cloned() {
            let _ = fs::remove_file(inner.directory.join(format!("{stem}.json")));
            let _ = fs::remove_file(inner.directory.join(format!("{stem}.bin")));
            records.remove(0);
        } else {
            break;
        }
    }
    while records.iter().map(|(_, _, size)| *size).sum::<usize>() > inner.max_bytes
        && !records.is_empty()
    {
        let (stem, _, _) = records.remove(0);
        let _ = fs::remove_file(inner.directory.join(format!("{stem}.json")));
        let _ = fs::remove_file(inner.directory.join(format!("{stem}.bin")));
    }
}

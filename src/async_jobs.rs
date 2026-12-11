use crate::contract::{RenderRequest, canonical_json_string, canonical_render_document};
use crate::engine::RenderArtifact;
use crate::error::{RenderError, RenderResult};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;
pub const PAYLOAD_VERSION: &[u8] = b"vipercapture-open-async-v1\0";
pub const MAX_WEBHOOK_ATTEMPTS: u32 = 10;
pub const MAX_JOB_LOG_ENTRIES: i64 = 200;

#[derive(Debug, Clone)]
pub struct JobSettings {
    pub data_dir: PathBuf,
    pub queue_limit: usize,
    pub worker_count: usize,
    pub queue_ttl: Duration,
    pub result_ttl: Duration,
    pub metadata_ttl: Duration,
    pub max_attempts: u32,
    pub poll_seconds: f64,
}
impl JobSettings {
    pub fn from_env(default_workers: usize, allow_zero_workers: bool) -> Self {
        fn positive(name: &str, default: usize) -> usize {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|v| *v > 0)
                .unwrap_or(default)
        }
        fn nonnegative(name: &str, default: usize) -> usize {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        }
        let root = PathBuf::from(
            std::env::var("VIPERCAPTURE_DATA_DIR").unwrap_or_else(|_| ".vipercapture".into()),
        );
        let workers = if allow_zero_workers {
            nonnegative("VIPERCAPTURE_JOB_WORKERS", default_workers)
        } else {
            positive("VIPERCAPTURE_JOB_WORKERS", default_workers)
        };
        Self {
            data_dir: root,
            queue_limit: positive("VIPERCAPTURE_JOB_QUEUE_LIMIT", 30),
            worker_count: workers,
            queue_ttl: Duration::seconds(positive("VIPERCAPTURE_JOB_QUEUE_TTL_SECONDS", 900) as i64),
            result_ttl: Duration::seconds(
                positive("VIPERCAPTURE_JOB_RESULT_TTL_SECONDS", 3600) as i64
            ),
            metadata_ttl: Duration::seconds(
                positive("VIPERCAPTURE_JOB_METADATA_TTL_SECONDS", 86400) as i64,
            ),
            max_attempts: positive("VIPERCAPTURE_JOB_MAX_ATTEMPTS", 3) as u32,
            poll_seconds: 5.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct JobRecord {
    pub id: String,
    pub request_id: String,
    pub status: String,
    pub payload: Option<Vec<u8>>,
    pub attempt_count: u32,
    pub available_at: DateTime<Utc>,
    pub queue_expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub idempotency_key: Option<String>,
    pub request_fingerprint: Option<Vec<u8>>,
    pub webhook_payload: Option<Vec<u8>>,
    pub webhook_event_status: Option<String>,
    pub webhook_attempt_count: u32,
    pub webhook_available_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub artifact_key: Option<String>,
    pub media_type: Option<String>,
    pub filename: Option<String>,
    pub artifact_bytes: Option<i64>,
    pub result_expires_at: Option<DateTime<Utc>>,
    pub queue_ms: Option<i64>,
    pub render_ms: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub error_retryable: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct JobLogEntry {
    pub seq: i64,
    pub job_id: String,
    pub created_at: DateTime<Utc>,
    pub level: String,
    pub event: String,
    pub attempt: u32,
    pub message: String,
}

fn time_text(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.9f+00:00").to_string()
}
fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|v| v.with_timezone(&Utc))
}
fn now() -> DateTime<Utc> {
    Utc::now()
}

pub fn job_cursor(job: &JobRecord) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!("{}\0{}", time_text(job.created_at), job.id).as_bytes())
}
pub fn parse_job_cursor(value: &str) -> RenderResult<(DateTime<Utc>, String)> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| {
            RenderError::new(
                "invalid_job_cursor",
                "The job cursor is invalid.",
                422,
                false,
            )
        })?;
    let text = String::from_utf8(bytes).map_err(|_| {
        RenderError::new(
            "invalid_job_cursor",
            "The job cursor is invalid.",
            422,
            false,
        )
    })?;
    let Some((created, id)) = text.split_once('\0') else {
        return Err(RenderError::new(
            "invalid_job_cursor",
            "The job cursor is invalid.",
            422,
            false,
        ));
    };
    let Some(created) = parse_time(created) else {
        return Err(RenderError::new(
            "invalid_job_cursor",
            "The job cursor is invalid.",
            422,
            false,
        ));
    };
    if Uuid::parse_str(id).is_err() {
        return Err(RenderError::new(
            "invalid_job_cursor",
            "The job cursor is invalid.",
            422,
            false,
        ));
    }
    Ok((created, id.to_string()))
}

#[derive(Clone)]
pub struct PayloadCipher {
    key: [u8; 32],
}
impl PayloadCipher {
    /// Read key material without following symlinks: the file is the root of
    /// trust for every queued job, so a swapped-in link must not redirect it.
    #[cfg(unix)]
    fn read_key_material(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "async job key is not a regular file",
            ));
        }
        use std::io::Read;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    #[cfg(not(unix))]
    fn read_key_material(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    pub fn for_data_dir(data_dir: &std::path::Path) -> RenderResult<Self> {
        let supplied = std::env::var("VIPERCAPTURE_JOB_SECRET").unwrap_or_default();
        if !supplied.is_empty() {
            let digest = Sha256::digest([PAYLOAD_VERSION, supplied.as_bytes()].concat());
            let mut key = [0u8; 32];
            key.copy_from_slice(&digest);
            return Ok(Self { key });
        }
        std::fs::create_dir_all(data_dir).map_err(|e| {
            RenderError::internal(format!(
                "async job data directory could not be created: {e}"
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = data_dir.join("async-jobs.key");
        // Key derivation mirrors Python exactly: the file holds raw key
        // material (at least 32 bytes) and the cipher key is
        // sha256(PAYLOAD_VERSION + material), so a data directory upgrades
        // in place without losing queued jobs or pending webhooks.
        let material = match Self::read_key_material(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut fresh = [0u8; 32];
                rand::rng().fill_bytes(&mut fresh);
                // Atomic creation: two processes starting together must not
                // end up with different keys. Write a temporary file, then
                // hard-link it into place; the loser of the link race reads
                // the winner's material.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    let temporary =
                        data_dir.join(format!(".async-jobs.key.{}.tmp", Uuid::new_v4()));
                    let written = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&temporary)
                        .and_then(|mut file| {
                            use std::io::Write;
                            file.write_all(&fresh)?;
                            file.sync_all()
                        });
                    if let Err(error) = written {
                        return Err(RenderError::internal(format!(
                            "async job key could not be written: {error}"
                        )));
                    }
                    match std::fs::hard_link(&temporary, &path) {
                        Ok(()) => {
                            let _ = std::fs::remove_file(&temporary);
                            // fsync the directory so the linked name itself is
                            // durable, not just the bytes it points at.
                            if let Ok(dir) = std::fs::File::open(data_dir) {
                                let _ = dir.sync_all();
                            }
                            fresh.to_vec()
                        }
                        Err(_) if path.exists() => {
                            // Lost the race: adopt the winner's key.
                            let _ = std::fs::remove_file(&temporary);
                            Self::read_key_material(&path).map_err(|e| {
                                RenderError::internal(format!(
                                    "async job key could not be read: {e}"
                                ))
                            })?
                        }
                        Err(error) => {
                            let _ = std::fs::remove_file(&temporary);
                            return Err(RenderError::internal(format!(
                                "async job key could not be written: {error}"
                            )));
                        }
                    }
                }
                #[cfg(not(unix))]
                {
                    std::fs::write(&path, fresh).map_err(|e| {
                        RenderError::internal(format!("async job key could not be written: {e}"))
                    })?;
                    fresh.to_vec()
                }
            }
            Err(error) => {
                return Err(RenderError::internal(format!(
                    "async job key could not be read: {error}"
                )));
            }
        };
        if material.len() < 32 {
            return Err(RenderError::internal(
                "async job key must contain at least 32 bytes",
            ));
        }
        let digest = Sha256::digest([PAYLOAD_VERSION, &material].concat());
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        Ok(Self { key })
    }
    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new((&self.key).into())
    }
    fn encrypt_bytes(&self, associated: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut nonce_bytes = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let encrypted = self
            .cipher()
            .encrypt(
                nonce,
                aes_gcm::aead::Payload {
                    msg: plaintext,
                    aad: associated,
                },
            )
            .expect("AES-GCM encryption cannot fail for valid keys");
        [nonce_bytes.to_vec(), encrypted].concat()
    }
    fn decrypt_bytes(&self, associated: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
        if bytes.len() <= 28 {
            return None;
        }
        let nonce = Nonce::from_slice(&bytes[..12]);
        self.cipher()
            .decrypt(
                nonce,
                aes_gcm::aead::Payload {
                    msg: &bytes[12..],
                    aad: associated,
                },
            )
            .ok()
    }
    pub fn encrypt(&self, job_id: &str, payload: &RenderRequest) -> Vec<u8> {
        let document = canonical_render_document(payload, false);
        self.encrypt_bytes(
            job_id.as_bytes(),
            canonical_json_string(&document).as_bytes(),
        )
    }
    pub fn decrypt(&self, job: &JobRecord) -> RenderResult<RenderRequest> {
        let Some(payload) = &job.payload else {
            return Err(RenderError::new(
                "job_payload_unavailable",
                "The queued render input is no longer available.",
                409,
                false,
            ));
        };
        let Some(plaintext) = self.decrypt_bytes(job.id.as_bytes(), payload) else {
            return Err(RenderError::new(
                "job_payload_invalid",
                "The queued render input could not be authenticated.",
                409,
                false,
            ));
        };
        let value: Value = serde_json::from_slice(&plaintext).map_err(|_| {
            RenderError::new(
                "job_payload_invalid",
                "The queued render input could not be authenticated.",
                409,
                false,
            )
        })?;
        RenderRequest::validate_value(value).map_err(|_| {
            RenderError::new(
                "job_payload_invalid",
                "The queued render input could not be authenticated.",
                409,
                false,
            )
        })
    }
    pub fn encrypt_webhook(&self, job_id: &str, url: &str) -> Vec<u8> {
        self.encrypt_bytes(format!("{job_id}\0webhook").as_bytes(), url.as_bytes())
    }
    pub fn decrypt_webhook(&self, job: &JobRecord) -> Option<String> {
        let payload = job.webhook_payload.as_ref()?;
        let bytes = self.decrypt_bytes(format!("{}\0webhook", job.id).as_bytes(), payload)?;
        String::from_utf8(bytes).ok()
    }
    pub fn fingerprint(&self, payload: &RenderRequest) -> Vec<u8> {
        let document = canonical_render_document(payload, false);
        let mut mac =
            <HmacSha256 as Mac>::new_from_slice(&self.key).expect("hmac accepts arbitrary keys");
        mac.update(PAYLOAD_VERSION);
        mac.update(b"fingerprint");
        mac.update(canonical_json_string(&document).as_bytes());
        mac.finalize().into_bytes().to_vec()
    }
    pub fn fingerprint_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        let mut mac =
            <HmacSha256 as Mac>::new_from_slice(&self.key).expect("hmac accepts arbitrary keys");
        mac.update(PAYLOAD_VERSION);
        mac.update(b"fingerprint");
        mac.update(bytes);
        mac.finalize().into_bytes().to_vec()
    }
    pub fn encrypt_artifact(&self, job_id: &str, body: &[u8]) -> Vec<u8> {
        self.encrypt_bytes(format!("{job_id}\0artifact").as_bytes(), body)
    }
    pub fn decrypt_artifact(&self, job_id: &str, body: &[u8]) -> Option<Vec<u8>> {
        self.decrypt_bytes(format!("{job_id}\0artifact").as_bytes(), body)
    }
}

#[derive(Clone)]
pub struct AsyncJobService {
    inner: Arc<AsyncJobInner>,
}
pub enum ArtifactBackend {
    Local,
    S3(std::sync::Arc<crate::s3::S3ArtifactStore>),
}

pub struct AsyncJobInner {
    pub settings: JobSettings,
    pub cipher: PayloadCipher,
    pub artifacts: ArtifactBackend,
    db: Mutex<Connection>,
    notify: Notify,
    last_maintain: Mutex<Option<std::time::Instant>>,
}

fn open_database(path: &std::path::Path) -> RenderResult<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            RenderError::internal(format!("job database directory could not be created: {e}"))
        })?;
    }
    let connection = Connection::open(path)
        .map_err(|e| RenderError::internal(format!("job database could not be opened: {e}")))?;
    connection.pragma_update(None, "journal_mode", "WAL").ok();
    connection.pragma_update(None, "synchronous", "FULL").ok();
    connection
        .execute_batch(
            r#"
        CREATE TABLE IF NOT EXISTS jobs(
            id TEXT PRIMARY KEY,
            request_id TEXT NOT NULL,
            status TEXT NOT NULL,
            payload BLOB,
            attempt_count INTEGER NOT NULL,
            available_at TEXT NOT NULL,
            queue_expires_at TEXT NOT NULL,
            created_at TEXT NOT NULL,
            idempotency_key TEXT UNIQUE,
            request_fingerprint BLOB,
            webhook_payload BLOB,
            webhook_event_status TEXT,
            webhook_attempt_count INTEGER NOT NULL DEFAULT 0,
            webhook_available_at TEXT,
            started_at TEXT,
            completed_at TEXT,
            artifact_key TEXT,
            media_type TEXT,
            filename TEXT,
            artifact_bytes INTEGER,
            result_expires_at TEXT,
            queue_ms INTEGER,
            render_ms INTEGER,
            error_code TEXT,
            error_message TEXT,
            error_retryable INTEGER
        );
        CREATE INDEX IF NOT EXISTS jobs_created ON jobs(created_at,id);
        CREATE INDEX IF NOT EXISTS jobs_claim ON jobs(status,available_at);
        CREATE TABLE IF NOT EXISTS job_logs(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            job_id TEXT NOT NULL,
            created_at TEXT NOT NULL,
            level TEXT NOT NULL,
            event TEXT NOT NULL,
            attempt INTEGER NOT NULL,
            message TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS job_logs_job ON job_logs(job_id,seq);
        CREATE TABLE IF NOT EXISTS bulk_idempotency(
            idempotency_key TEXT PRIMARY KEY,
            request_fingerprint BLOB NOT NULL,
            created_at TEXT NOT NULL
        );
    "#,
        )
        .map_err(|e| {
            RenderError::internal(format!("job database schema could not be created: {e}"))
        })?;
    Ok(connection)
}

fn sql_bool(value: Option<i64>) -> Option<bool> {
    value.map(|v| v != 0)
}

fn row_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRecord> {
    Ok(JobRecord {
        id: row.get(0)?,
        request_id: row.get(1)?,
        status: row.get(2)?,
        payload: row.get(3)?,
        attempt_count: row.get::<_, i64>(4)? as u32,
        available_at: parse_time(&row.get::<_, String>(5)?).unwrap_or_else(now),
        queue_expires_at: parse_time(&row.get::<_, String>(6)?).unwrap_or_else(now),
        created_at: parse_time(&row.get::<_, String>(7)?).unwrap_or_else(now),
        idempotency_key: row.get(8)?,
        request_fingerprint: row.get(9)?,
        webhook_payload: row.get(10)?,
        webhook_event_status: row.get(11)?,
        webhook_attempt_count: row.get::<_, i64>(12)? as u32,
        webhook_available_at: row
            .get::<_, Option<String>>(13)?
            .and_then(|v| parse_time(&v)),
        started_at: row
            .get::<_, Option<String>>(14)?
            .and_then(|v| parse_time(&v)),
        completed_at: row
            .get::<_, Option<String>>(15)?
            .and_then(|v| parse_time(&v)),
        artifact_key: row.get(16)?,
        media_type: row.get(17)?,
        filename: row.get(18)?,
        artifact_bytes: row.get(19)?,
        result_expires_at: row
            .get::<_, Option<String>>(20)?
            .and_then(|v| parse_time(&v)),
        queue_ms: row.get(21)?,
        render_ms: row.get(22)?,
        error_code: row.get(23)?,
        error_message: row.get(24)?,
        error_retryable: sql_bool(row.get(25)?),
    })
}
const JOB_COLUMNS: &str = "id,request_id,status,payload,attempt_count,available_at,queue_expires_at,created_at,idempotency_key,request_fingerprint,webhook_payload,webhook_event_status,webhook_attempt_count,webhook_available_at,started_at,completed_at,artifact_key,media_type,filename,artifact_bytes,result_expires_at,queue_ms,render_ms,error_code,error_message,error_retryable";

impl AsyncJobService {
    pub async fn create(settings: JobSettings) -> RenderResult<Self> {
        std::fs::create_dir_all(&settings.data_dir).map_err(|e| {
            RenderError::internal(format!(
                "async job data directory could not be created: {e}"
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &settings.data_dir,
                std::fs::Permissions::from_mode(0o700),
            );
        }
        std::fs::create_dir_all(settings.data_dir.join("artifacts")).map_err(|e| {
            RenderError::internal(format!(
                "async artifact directory could not be created: {e}"
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                settings.data_dir.join("artifacts"),
                std::fs::Permissions::from_mode(0o700),
            );
        }
        let cipher = PayloadCipher::for_data_dir(&settings.data_dir)?;
        let connection = open_database(&settings.data_dir.join("jobs.sqlite3"))?;
        let artifacts = if std::env::var("VIPERCAPTURE_S3_BUCKET").is_ok() {
            let config = crate::s3::S3Config::from_environment()?;
            let ttl = settings.result_ttl.num_seconds();
            let store = std::sync::Arc::new(crate::s3::S3ArtifactStore::new(config, ttl));
            store.start().await.map_err(|e| {
                RenderError::new("artifact_store_unavailable", &e.message, 503, false)
            })?;
            ArtifactBackend::S3(store)
        } else {
            ArtifactBackend::Local
        };
        let service = Self {
            inner: Arc::new(AsyncJobInner {
                settings,
                cipher,
                artifacts,
                db: Mutex::new(connection),
                notify: Notify::new(),
                // None means maintenance has never run, so the first pass is
                // never throttled — subtracting an hour from Instant is not
                // representable on every platform.
                last_maintain: Mutex::new(None),
            }),
        };
        service.requeue_running().await?;
        service.maintain().await;
        Ok(service)
    }

    pub async fn start_workers<F, Fut>(self, workers: usize, renderer: F)
    where
        F: Fn(RenderRequest, JobRecord) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(RenderArtifact, u64), RenderError>>
            + Send
            + 'static,
    {
        if workers == 0 {
            return;
        }
        let renderer = Arc::new(renderer);
        for _ in 0..workers {
            let service = self.clone();
            let renderer = renderer.clone();
            tokio::spawn(async move {
                service.worker_loop(renderer).await;
            });
        }
    }

    pub async fn submit(
        &self,
        payload: &RenderRequest,
        request_id: &str,
        idempotency_key: Option<&str>,
        request_fingerprint: Option<Vec<u8>>,
    ) -> RenderResult<JobRecord> {
        self.maintain().await;
        if let Some(existing) = self
            .existing(payload, idempotency_key, request_fingerprint.clone())
            .await?
        {
            return Ok(existing);
        }
        let now = now();
        let id = Uuid::new_v4().to_string();
        let fingerprint =
            request_fingerprint.unwrap_or_else(|| self.inner.cipher.fingerprint(payload));
        let job = JobRecord {
            id: id.clone(),
            request_id: request_id.into(),
            status: "queued".into(),
            payload: Some(self.inner.cipher.encrypt(&id, payload)),
            attempt_count: 0,
            available_at: now,
            queue_expires_at: now + self.inner.settings.queue_ttl,
            created_at: now,
            idempotency_key: idempotency_key.map(str::to_string),
            request_fingerprint: Some(fingerprint),
            webhook_payload: payload
                .delivery
                .webhook_url
                .as_ref()
                .map(|url| self.inner.cipher.encrypt_webhook(&id, &url.to_string())),
            webhook_event_status: None,
            webhook_attempt_count: 0,
            webhook_available_at: None,
            started_at: None,
            completed_at: None,
            artifact_key: None,
            media_type: None,
            filename: None,
            artifact_bytes: None,
            result_expires_at: None,
            queue_ms: None,
            render_ms: None,
            error_code: None,
            error_message: None,
            error_retryable: None,
        };
        let insert_result = {
            let db = self.inner.db.lock().await;
            let active: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM jobs WHERE status IN ('queued','running')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if active as usize >= self.inner.settings.queue_limit {
                return Err(RenderError::new(
                    "async_queue_full",
                    "The async render queue is full.",
                    503,
                    true,
                )
                .details(json!({"limit":self.inner.settings.queue_limit}))
                .header("Retry-After", "5"));
            }
            db.execute(
                "INSERT INTO jobs(id,request_id,status,payload,attempt_count,available_at,queue_expires_at,created_at,idempotency_key,request_fingerprint,webhook_payload,webhook_event_status,webhook_attempt_count) VALUES(?1,?2,'queued',?3,0,?4,?5,?6,?7,?8,?9,NULL,0)",
                params![job.id,job.request_id,job.payload,time_text(job.available_at),time_text(job.queue_expires_at),time_text(job.created_at),job.idempotency_key,job.request_fingerprint,job.webhook_payload],
            )
        };
        match insert_result {
            Ok(_) => {
                self.record_log(&job.id, "info", "job.queued", "Job accepted.", 0)
                    .await;
                self.inner.notify.notify_waiters();
                Ok(job)
            }
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                // Two concurrent submits with the same key race the unique
                // constraint; the loser still gets the original job when the
                // payloads are identical, and the 409 only when they differ.
                if let Ok(Some(existing)) = self
                    .existing(payload, idempotency_key, job.request_fingerprint.clone())
                    .await
                {
                    return Ok(existing);
                }
                Err(RenderError::new(
                    "idempotency_key_conflict",
                    "The Idempotency-Key was already used for a different request.",
                    409,
                    false,
                ))
            }
            Err(error) => Err(RenderError::internal(format!(
                "job could not be stored: {error}"
            ))),
        }
    }

    pub async fn existing(
        &self,
        payload: &RenderRequest,
        idempotency_key: Option<&str>,
        request_fingerprint: Option<Vec<u8>>,
    ) -> RenderResult<Option<JobRecord>> {
        let Some(key) = idempotency_key else {
            return Ok(None);
        };
        let fingerprint =
            request_fingerprint.unwrap_or_else(|| self.inner.cipher.fingerprint(payload));
        let job = {
            let db = self.inner.db.lock().await;
            let query = format!("SELECT {JOB_COLUMNS} FROM jobs WHERE idempotency_key=?1");
            db.query_row(&query, params![key], row_job)
                .optional()
                .map_err(|e| RenderError::internal(format!("job lookup failed: {e}")))?
        };
        let Some(job) = job else { return Ok(None) };
        if job.request_fingerprint.as_deref() != Some(fingerprint.as_slice()) {
            return Err(RenderError::new(
                "idempotency_key_conflict",
                "The Idempotency-Key was already used for a different request.",
                409,
                false,
            ));
        }
        Ok(Some(job))
    }

    pub async fn get(&self, job_id: &str) -> RenderResult<Option<JobRecord>> {
        self.maintain().await;
        let db = self.inner.db.lock().await;
        let query = format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id=?1");
        db.query_row(&query, params![job_id], row_job)
            .optional()
            .map_err(|e| RenderError::internal(format!("job lookup failed: {e}")))
    }

    pub async fn list(
        &self,
        limit: usize,
        after: Option<&str>,
        status: Option<&str>,
        project_id: Option<&str>,
    ) -> RenderResult<Vec<JobRecord>> {
        if let Some(status) = status
            && !matches!(
                status,
                "queued" | "running" | "succeeded" | "failed" | "cancelled" | "expired"
            )
        {
            return Err(RenderError::new(
                "invalid_job_status",
                "The job status filter is invalid.",
                422,
                false,
            ));
        }
        let cursor = after.map(parse_job_cursor).transpose()?;
        self.maintain().await;
        let db = self.inner.db.lock().await;
        let mut sql = format!("SELECT {JOB_COLUMNS} FROM jobs WHERE 1=1");
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(status) = status {
            sql.push_str(" AND status=?");
            values.push(status.to_string().into());
        }
        if let Some(project_id) = project_id {
            sql.push_str(" AND request_id LIKE ?");
            values.push(format!("_project-{project_id}:%").into());
        }
        if let Some((created, id)) = cursor {
            sql.push_str(" AND (created_at<? OR (created_at=? AND id<?))");
            values.push(time_text(created).into());
            values.push(time_text(created).into());
            values.push(id.into());
        }
        sql.push_str(" ORDER BY created_at DESC,id DESC LIMIT ?");
        values.push((limit as i64).into());
        let mut statement = db
            .prepare(&sql)
            .map_err(|e| RenderError::internal(format!("job listing failed: {e}")))?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values), row_job)
            .map_err(|e| RenderError::internal(format!("job listing failed: {e}")))?;
        let mut output = Vec::new();
        for row in rows {
            output
                .push(row.map_err(|e| RenderError::internal(format!("job listing failed: {e}")))?);
        }
        Ok(output)
    }

    pub async fn logs(
        &self,
        job_id: &str,
        after: Option<i64>,
        limit: usize,
    ) -> RenderResult<Vec<JobLogEntry>> {
        let db = self.inner.db.lock().await;
        let mut sql =
            "SELECT seq,job_id,created_at,level,event,attempt,message FROM job_logs WHERE job_id=?"
                .to_string();
        let mut values: Vec<rusqlite::types::Value> = vec![job_id.to_string().into()];
        if let Some(after) = after {
            sql.push_str(" AND seq>?");
            values.push(after.into());
        }
        sql.push_str(" ORDER BY seq ASC LIMIT ?");
        values.push((limit as i64).into());
        let mut statement = db
            .prepare(&sql)
            .map_err(|e| RenderError::internal(format!("job log lookup failed: {e}")))?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values), |row| {
                Ok(JobLogEntry {
                    seq: row.get(0)?,
                    job_id: row.get(1)?,
                    created_at: parse_time(&row.get::<_, String>(2)?).unwrap_or_else(now),
                    level: row.get(3)?,
                    event: row.get(4)?,
                    attempt: row.get::<_, i64>(5)? as u32,
                    message: row.get(6)?,
                })
            })
            .map_err(|e| RenderError::internal(format!("job log lookup failed: {e}")))?;
        let mut output = Vec::new();
        for row in rows {
            output.push(
                row.map_err(|e| RenderError::internal(format!("job log lookup failed: {e}")))?,
            );
        }
        Ok(output)
    }

    pub async fn record_log(
        &self,
        job_id: &str,
        level: &str,
        event: &str,
        message: &str,
        attempt: u32,
    ) {
        let result = {
            let db = self.inner.db.lock().await;
            db.execute("INSERT INTO job_logs(job_id,created_at,level,event,attempt,message) VALUES(?1,?2,?3,?4,?5,?6)",params![job_id,time_text(now()),level,event,attempt as i64,message])
        };
        if result.is_ok() {
            let db = self.inner.db.lock().await;
            db.execute("DELETE FROM job_logs WHERE job_id=?1 AND seq NOT IN (SELECT seq FROM job_logs WHERE job_id=?1 ORDER BY seq DESC LIMIT ?2)",params![job_id,MAX_JOB_LOG_ENTRIES]).ok();
        }
    }

    pub async fn cancel(&self, job_id: &str) -> RenderResult<Option<JobRecord>> {
        self.maintain().await;
        let outcome = {
            let db = self.inner.db.lock().await;
            let status: Option<String> = db
                .query_row(
                    "SELECT status FROM jobs WHERE id=?1",
                    params![job_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| RenderError::internal(format!("job lookup failed: {e}")))?;
            match status.as_deref() {
                None => Ok(None),
                Some("running") => Err(RenderError::new(
                    "job_already_running",
                    "A running job cannot be cancelled safely.",
                    409,
                    false,
                )),
                Some("queued") => {
                    db.execute("UPDATE jobs SET status='cancelled',payload=NULL,completed_at=?2,error_code='job_cancelled',error_message='The queued job was cancelled.',error_retryable=0,webhook_event_status=CASE WHEN webhook_payload IS NOT NULL THEN 'cancelled' ELSE webhook_event_status END,webhook_attempt_count=CASE WHEN webhook_payload IS NOT NULL THEN 0 ELSE webhook_attempt_count END,webhook_available_at=CASE WHEN webhook_payload IS NOT NULL THEN ?2 ELSE webhook_available_at END WHERE id=?1 AND status='queued'",params![job_id,time_text(now())]).map_err(|e|RenderError::internal(format!("job cancellation failed: {e}")))?;
                    Ok(Some(()))
                }
                Some(_) => Ok(Some(())),
            }
        }?;
        if outcome.is_some() {
            self.record_log(job_id, "info", "job.cancelled", "Job cancelled.", 0)
                .await;
        }
        self.get(job_id).await
    }

    async fn requeue_running(&self) -> RenderResult<()> {
        let db = self.inner.db.lock().await;
        db.execute("UPDATE jobs SET status='queued',started_at=NULL,available_at=?1 WHERE status='running' AND attempt_count<?2",params![time_text(now()),self.inner.settings.max_attempts as i64]).ok();
        db.execute("UPDATE jobs SET status='expired',payload=NULL,completed_at=?1,error_code='job_queue_expired',error_message='The interrupted job expired.',error_retryable=0,webhook_event_status=CASE WHEN webhook_payload IS NOT NULL THEN 'failed' ELSE webhook_event_status END,webhook_attempt_count=CASE WHEN webhook_payload IS NOT NULL THEN 0 ELSE webhook_attempt_count END,webhook_available_at=CASE WHEN webhook_payload IS NOT NULL THEN ?1 ELSE webhook_available_at END WHERE status='running' AND attempt_count>=?2",params![time_text(now()),self.inner.settings.max_attempts as i64]).ok();
        Ok(())
    }

    pub async fn maintain(&self) {
        // Runs on every job API call, so it is throttled to one pass per poll
        // interval. S3 maintenance in particular is a ListObjectsV2 plus up to
        // 25 HEADs — during an S3 brownout every status read would otherwise
        // stall behind it.
        {
            let mut last = self.inner.last_maintain.lock().await;
            let instant = std::time::Instant::now();
            if let Some(previous) = *last {
                if instant.duration_since(previous)
                    < std::time::Duration::from_secs_f64(self.inner.settings.poll_seconds)
                {
                    return;
                }
            }
            *last = Some(instant);
        }
        let artifact_keys = {
            let db = self.inner.db.lock().await;
            let now_text = time_text(now());
            db.execute("UPDATE jobs SET status='expired',payload=NULL,completed_at=?1,error_code='job_queue_expired',error_message='The job expired before a worker could start it.',error_retryable=1,webhook_event_status=CASE WHEN webhook_payload IS NOT NULL THEN 'failed' ELSE webhook_event_status END,webhook_attempt_count=CASE WHEN webhook_payload IS NOT NULL THEN 0 ELSE webhook_attempt_count END,webhook_available_at=CASE WHEN webhook_payload IS NOT NULL THEN ?1 ELSE webhook_available_at END WHERE status='queued' AND queue_expires_at<=?1",params![now_text]).ok();
            let keys:Vec<String>=db.prepare("SELECT artifact_key FROM jobs WHERE status='succeeded' AND result_expires_at IS NOT NULL AND result_expires_at<=?1").and_then(|mut st|{
                let rows=st.query_map(params![now_text],|r|r.get(0))?;
                Ok(rows.flatten().collect())
            }).unwrap_or_default();
            db.execute("UPDATE jobs SET status='expired',error_code='async_result_expired',error_message='The async job result is no longer available.',error_retryable=0 WHERE status='succeeded' AND result_expires_at IS NOT NULL AND result_expires_at<=?1",params![now_text]).ok();
            // Metadata expiry removes terminal rows after the longer retention window.
            db.execute("DELETE FROM jobs WHERE status IN ('failed','cancelled','expired') AND completed_at IS NOT NULL AND completed_at<=?1",params![time_text(now()-self.inner.settings.metadata_ttl)]).ok();
            keys
        };
        match &self.inner.artifacts {
            ArtifactBackend::Local => {
                for key in artifact_keys {
                    let _ = std::fs::remove_file(self.artifact_path(&key));
                }
            }
            ArtifactBackend::S3(store) => {
                for key in artifact_keys {
                    let _ = store.delete(&key).await;
                }
                let _ = store.maintain().await;
            }
        }
    }

    fn artifact_path(&self, key: &str) -> PathBuf {
        self.inner
            .settings
            .data_dir
            .join("artifacts")
            .join(format!("{key}.bin"))
    }

    async fn claim(&self) -> RenderResult<Option<JobRecord>> {
        let db = self.inner.db.lock().await;
        let now_text = time_text(now());
        let candidate:Option<String>=db.query_row("SELECT id FROM jobs WHERE status='queued' AND available_at<=?1 AND queue_expires_at>?1 ORDER BY created_at ASC LIMIT 1",params![now_text],|r|r.get(0)).optional().map_err(|e|RenderError::internal(format!("job claim failed: {e}")))?;
        let Some(id) = candidate else { return Ok(None) };
        let changed=db.execute("UPDATE jobs SET status='running',attempt_count=attempt_count+1,started_at=?2 WHERE id=?1 AND status='queued'",params![id,now_text]).map_err(|e|RenderError::internal(format!("job claim failed: {e}")))?;
        if changed == 0 {
            return Ok(None);
        }
        drop(db);
        self.get(&id).await
    }

    async fn worker_loop<F, Fut>(&self, renderer: Arc<F>)
    where
        F: Fn(RenderRequest, JobRecord) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(RenderArtifact, u64), RenderError>>
            + Send
            + 'static,
    {
        loop {
            match self.claim().await {
                Ok(Some(job)) => self.process(job, renderer.clone()).await,
                Ok(None) => {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs_f64(self.inner.settings.poll_seconds),
                        self.inner.notify.notified(),
                    )
                    .await;
                }
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_secs_f64(
                        self.inner.settings.poll_seconds,
                    ))
                    .await
                }
            }
        }
    }

    async fn process<F, Fut>(&self, job: JobRecord, renderer: Arc<F>)
    where
        F: Fn(RenderRequest, JobRecord) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(RenderArtifact, u64), RenderError>>
            + Send
            + 'static,
    {
        let payload = match self.inner.cipher.decrypt(&job) {
            Ok(payload) => payload,
            Err(error) => {
                self.fail(&job, &error).await;
                return;
            }
        };
        self.record_log(
            &job.id,
            "info",
            "render.started",
            &format!(
                "Rendering {} with {}.",
                payload.output.as_str(),
                payload.engine.as_str()
            ),
            job.attempt_count,
        )
        .await;
        match renderer(payload, job.clone()).await {
            Ok((artifact, render_ms)) => {
                let key = match &self.inner.artifacts {
                    ArtifactBackend::Local => {
                        let key = Uuid::new_v4().to_string();
                        let encrypted = self.inner.cipher.encrypt_artifact(&job.id, &artifact.body);
                        if let Err(error) = std::fs::write(self.artifact_path(&key), encrypted) {
                            self.fail(
                                &job,
                                &RenderError::internal(format!(
                                    "async artifact could not be stored: {error}"
                                )),
                            )
                            .await;
                            return;
                        }
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = std::fs::set_permissions(
                                self.artifact_path(&key),
                                std::fs::Permissions::from_mode(0o600),
                            );
                        }
                        key
                    }
                    ArtifactBackend::S3(store) => {
                        match store
                            .put(
                                &job.id,
                                &artifact.body,
                                &artifact.media_type,
                                &artifact.filename,
                            )
                            .await
                        {
                            Ok(stored) => stored.key,
                            Err(error) => {
                                self.fail(&job, &error).await;
                                return;
                            }
                        }
                    }
                };
                let completed = now();
                let queue_ms = job
                    .started_at
                    .map(|started| (started - job.created_at).num_milliseconds().max(0))
                    .unwrap_or(0);
                let result_expires = completed + self.inner.settings.result_ttl;
                let db = self.inner.db.lock().await;
                let result=db.execute("UPDATE jobs SET status='succeeded',payload=NULL,completed_at=?2,artifact_key=?3,media_type=?4,filename=?5,artifact_bytes=?6,result_expires_at=?7,queue_ms=?8,render_ms=?9,webhook_event_status=CASE WHEN webhook_payload IS NOT NULL THEN 'succeeded' ELSE webhook_event_status END,webhook_available_at=CASE WHEN webhook_payload IS NOT NULL THEN ?2 ELSE webhook_available_at END WHERE id=?1 AND status='running' AND attempt_count=?10",
                    params![job.id,time_text(completed),key,artifact.media_type,artifact.filename,artifact.body.len() as i64,time_text(result_expires),queue_ms,render_ms as i64,job.attempt_count as i64]);
                drop(db);
                if result.is_ok() {
                    self.record_log(
                        &job.id,
                        "info",
                        "render.completed",
                        &format!(
                            "Render completed ({render_ms} ms, {} bytes, {}).",
                            artifact.body.len(),
                            artifact.media_type
                        ),
                        job.attempt_count,
                    )
                    .await;
                    self.inner.notify.notify_waiters();
                }
            }
            Err(error) => {
                // JobDeferred semantics: concurrency saturation and a browser
                // that is still starting are queue conditions, not attempt
                // failures — the job goes back without spending an attempt.
                // retryable matters: a browser that was never installed also
                // reports browser_unavailable, and deferring that forever
                // would keep the job circling until its queue expiry instead
                // of failing the way Python does.
                if matches!(error.code.as_str(), "job_deferred" | "browser_unavailable")
                    && error.retryable
                    && now() < job.queue_expires_at
                {
                    let delay = if error.code == "browser_unavailable" {
                        5
                    } else {
                        1
                    };
                    let available = now() + Duration::seconds(delay);
                    let db = self.inner.db.lock().await;
                    db.execute("UPDATE jobs SET status='queued',started_at=NULL,available_at=?2,attempt_count=MAX(attempt_count-1,0) WHERE id=?1 AND status='running' AND attempt_count=?3",params![job.id,time_text(available),job.attempt_count as i64]).ok();
                    drop(db);
                    self.inner.notify.notify_waiters();
                    return;
                }
                if error.retryable
                    && job.attempt_count < self.inner.settings.max_attempts
                    && now() < job.queue_expires_at
                {
                    self.record_log(
                        &job.id,
                        "warning",
                        "job.attempt_failed",
                        &format!("Attempt {} failed ({}).", job.attempt_count, error.code),
                        job.attempt_count,
                    )
                    .await;
                    let available = now() + Duration::seconds((job.attempt_count.min(5)) as i64);
                    let db = self.inner.db.lock().await;
                    db.execute("UPDATE jobs SET status='queued',started_at=NULL,available_at=?2 WHERE id=?1 AND status='running' AND attempt_count=?3",params![job.id,time_text(available),job.attempt_count as i64]).ok();
                    drop(db);
                    self.inner.notify.notify_waiters();
                } else {
                    self.fail(&job, &error).await;
                }
            }
        }
    }

    async fn fail(&self, job: &JobRecord, error: &RenderError) {
        let db = self.inner.db.lock().await;
        db.execute("UPDATE jobs SET status='failed',payload=NULL,completed_at=?2,error_code=?3,error_message=?4,error_retryable=?5,webhook_event_status=CASE WHEN webhook_payload IS NOT NULL THEN 'failed' ELSE webhook_event_status END,webhook_available_at=CASE WHEN webhook_payload IS NOT NULL THEN ?2 ELSE webhook_available_at END WHERE id=?1 AND status='running'",
            params![job.id,time_text(now()),error.code,error.message,if error.retryable{1}else{0}]).ok();
        drop(db);
        self.record_log(
            &job.id,
            "error",
            "job.failed",
            &format!("Job failed ({}): {}", error.code, error.message),
            job.attempt_count,
        )
        .await;
        self.inner.notify.notify_waiters();
    }

    pub fn cipher(&self) -> PayloadCipher {
        self.inner.cipher.clone()
    }
    pub fn data_dir(&self) -> PathBuf {
        self.inner.settings.data_dir.clone()
    }

    pub async fn claim_bulk_idempotency(&self, key: &str, fingerprint: &[u8]) -> RenderResult<()> {
        let db = self.inner.db.lock().await;
        let existing: Option<Vec<u8>> = db
            .query_row(
                "SELECT request_fingerprint FROM bulk_idempotency WHERE idempotency_key=?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| RenderError::internal(format!("bulk idempotency lookup failed: {e}")))?;
        if let Some(existing) = existing {
            if existing != fingerprint {
                return Err(RenderError::new(
                    "idempotency_key_conflict",
                    "The Idempotency-Key was already used for a different request.",
                    409,
                    false,
                ));
            }
            return Ok(());
        }
        db.execute("INSERT INTO bulk_idempotency(idempotency_key,request_fingerprint,created_at) VALUES(?1,?2,?3)",params![key,fingerprint,time_text(now())]).map_err(|e|RenderError::new("idempotency_key_conflict","The Idempotency-Key was already used for a different request.",409,false).details(json!({"reason":e.to_string()})))?;
        Ok(())
    }

    pub async fn result(&self, job: &JobRecord) -> RenderResult<Option<(Vec<u8>, String, String)>> {
        if job.status != "succeeded" {
            return Ok(None);
        }
        let Some(key) = &job.artifact_key else {
            return Ok(None);
        };
        if job
            .result_expires_at
            .is_some_and(|expires| expires <= now())
        {
            self.maintain().await;
            return Ok(None);
        }
        match &self.inner.artifacts {
            ArtifactBackend::Local => {
                let encrypted = match std::fs::read(self.artifact_path(key)) {
                    Ok(bytes) => bytes,
                    Err(_) => return Ok(None),
                };
                let Some(body) = self.inner.cipher.decrypt_artifact(&job.id, &encrypted) else {
                    return Ok(None);
                };
                Ok(Some((
                    body,
                    job.media_type
                        .clone()
                        .unwrap_or_else(|| "application/octet-stream".into()),
                    job.filename
                        .clone()
                        .unwrap_or_else(|| "vipercapture.bin".into()),
                )))
            }
            ArtifactBackend::S3(store) => {
                let Some(found) = store.get(key).await? else {
                    return Ok(None);
                };
                Ok(Some((
                    found.body.to_vec(),
                    found.media_type,
                    found.filename,
                )))
            }
        }
    }

    pub async fn deliver_webhooks(
        &self,
        webhook_secret: &str,
        public_url: &str,
        allow_private: bool,
    ) {
        if webhook_secret.len() < 32 {
            return;
        }
        loop {
            let jobs = {
                let db = self.inner.db.lock().await;
                let query = format!(
                    "SELECT {JOB_COLUMNS} FROM jobs WHERE webhook_payload IS NOT NULL AND webhook_event_status IS NOT NULL AND (webhook_available_at IS NULL OR webhook_available_at<=?1) LIMIT 20"
                );
                let mut st = match db.prepare(&query) {
                    Ok(v) => v,
                    Err(_) => return,
                };
                let rows = st.query_map(params![time_text(now())], row_job);
                match rows {
                    Ok(rows) => rows.flatten().collect::<Vec<_>>(),
                    Err(_) => Vec::new(),
                }
            };
            if jobs.is_empty() {
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs_f64(self.inner.settings.poll_seconds),
                    self.inner.notify.notified(),
                )
                .await;
                continue;
            }
            for job in jobs {
                self.deliver_webhook(&job, webhook_secret, public_url, allow_private)
                    .await;
            }
        }
    }

    async fn deliver_webhook(
        &self,
        job: &JobRecord,
        secret: &str,
        public_url: &str,
        allow_private: bool,
    ) {
        let Some(url) = self.inner.cipher.decrypt_webhook(job) else {
            // An undecryptable payload can never become deliverable — keeping
            // the row would reselect it on every poll and starve valid
            // webhooks behind it. Python drops it from the outbox the same way.
            let db = self.inner.db.lock().await;
            db.execute(
                "UPDATE jobs SET webhook_payload=NULL,webhook_event_status=NULL WHERE id=?1",
                params![job.id],
            )
            .ok();
            drop(db);
            self.record_log(
                &job.id,
                "error",
                "webhook.failed",
                "Webhook payload invalid.",
                job.attempt_count,
            )
            .await;
            return;
        };
        let mut document = public_job_document(job);
        if !public_url.is_empty() {
            for key in ["result_url", "status_url"] {
                if let Some(path) = document.get(key).and_then(Value::as_str) {
                    document[key] = json!(format!(
                        "{}/{}",
                        public_url.trim_end_matches('/'),
                        path.trim_start_matches('/')
                    ));
                }
            }
        }
        document["status"] = json!(
            job.webhook_event_status
                .clone()
                .unwrap_or_else(|| job.status.clone())
        );
        if document["status"] == json!("succeeded") {
            document["error"] = Value::Null;
        }
        let body=serde_json::to_vec(&json!({"schema_version":1,"event":format!("render.{}",document["status"].as_str().unwrap_or("unknown")),"job":document})).unwrap_or_default();
        let timestamp = chrono::Utc::now().timestamp().to_string();
        let mut mac = <HmacSha256 as Mac>::new_from_slice(secret.as_bytes())
            .expect("hmac accepts arbitrary keys");
        mac.update(timestamp.as_bytes());
        mac.update(b".");
        mac.update(&body);
        let signature = hex::encode(mac.finalize().into_bytes());
        let response =
            post_webhook_pinned(&url, body, timestamp, signature, &job.id, allow_private).await;
        let error_detail = match &response {
            Err(WebhookPostError::Validation) => ": invalid or unsafe webhook URL".to_string(),
            Err(WebhookPostError::Network(error)) => format!(": {error}"),
            Ok(r) if !r.status().is_success() => format!(": HTTP {}", r.status().as_u16()),
            _ => String::new(),
        };
        let success = response.as_ref().is_ok_and(|r| r.status().is_success());
        let nonretry = matches!(response, Err(WebhookPostError::Validation))
            || response
                .as_ref()
                .is_ok_and(|r| r.status().is_client_error() && r.status().as_u16() != 429);
        if success {
            let db = self.inner.db.lock().await;
            db.execute(
                "UPDATE jobs SET webhook_payload=NULL,webhook_event_status=NULL WHERE id=?1",
                params![job.id],
            )
            .ok();
            drop(db);
            self.record_log(
                &job.id,
                "info",
                "webhook.delivered",
                "Webhook delivered.",
                job.attempt_count,
            )
            .await;
        } else if nonretry || job.webhook_attempt_count + 1 >= MAX_WEBHOOK_ATTEMPTS {
            let db = self.inner.db.lock().await;
            db.execute(
                "UPDATE jobs SET webhook_payload=NULL,webhook_event_status=NULL WHERE id=?1",
                params![job.id],
            )
            .ok();
            drop(db);
            self.record_log(
                &job.id,
                "error",
                "webhook.dead_lettered",
                &format!("Webhook delivery failed permanently{error_detail}."),
                job.attempt_count,
            )
            .await;
        } else {
            let delay = (0.1f64 * 2f64.powi(job.webhook_attempt_count.min(15) as i32)).min(3600.0);
            let available = now() + Duration::milliseconds((delay * 1000.0) as i64);
            let db = self.inner.db.lock().await;
            db.execute("UPDATE jobs SET webhook_attempt_count=webhook_attempt_count+1,webhook_available_at=?2 WHERE id=?1",params![job.id,time_text(available)]).ok();
            drop(db);
            self.record_log(
                &job.id,
                "warning",
                "webhook.retry",
                &format!(
                    "Webhook delivery failed (attempt {}){error_detail}; retrying.",
                    job.webhook_attempt_count + 1
                ),
                job.attempt_count,
            )
            .await;
        }
    }
}

/// POST a webhook payload with DNS pinned to the addresses validated at
/// delivery time, so a rebind between validation and connect cannot redirect
/// the payload to a private host. Redirects are never followed: a 3xx is a
/// delivery failure, matching the Python dispatcher.
enum WebhookPostError {
    Validation,
    Network(reqwest::Error),
}

async fn post_webhook_pinned(
    url: &str,
    body: Vec<u8>,
    timestamp: String,
    signature: String,
    job_id: &str,
    allow_private: bool,
) -> Result<reqwest::Response, WebhookPostError> {
    let parsed = match url::Url::parse(url) {
        Ok(v) => v,
        Err(_) => return Err(WebhookPostError::Validation),
    };
    let scheme = parsed.scheme().to_string();
    if !matches!(scheme.as_str(), "http" | "https") || parsed.host_str().is_none() {
        return Err(WebhookPostError::Validation);
    }
    // The DNS pin key must be exactly what reqwest looks up at connect time:
    // the URL host unchanged — lowercase, trailing dot and IPv6 brackets
    // intact. Trimming or normalizing it here reopens the rebinding gap the
    // pin exists to close. Resolution strips the IPv6 brackets only because
    // `lookup_host` rejects them.
    let pin_host = parsed.host_str().unwrap_or_default().to_string();
    let lookup = pin_host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&pin_host)
        .to_string();
    let port = parsed.port_or_known_default().unwrap_or(80);
    let resolved = tokio::net::lookup_host((lookup.as_str(), port)).await;
    let addrs: Vec<std::net::SocketAddr> = match resolved {
        Ok(iter) => iter.collect(),
        Err(_) => Vec::new(),
    };
    if addrs.is_empty()
        || (!allow_private
            && !addrs
                .iter()
                .all(|addr| crate::net_policy::ip_is_public(addr.ip())))
    {
        return Err(WebhookPostError::Validation);
    }
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(&pin_host, &addrs)
        .no_proxy()
        .build()
    {
        Ok(client) => client,
        // Never fall back to an unpinned client: a client built without the
        // resolve override would follow the system resolver and undo the
        // validation above.
        Err(_) => return Err(WebhookPostError::Validation),
    };
    client
        .post(url)
        .body(body)
        .header("Content-Type", "application/json")
        .header("User-Agent", "ViperCapture-Webhook/1.0")
        .header("X-ViperCapture-Webhook-Timestamp", timestamp)
        .header(
            "X-ViperCapture-Webhook-Signature",
            format!("v1={signature}"),
        )
        .header("X-ViperCapture-Webhook-Id", job_id)
        .send()
        .await
        .map_err(WebhookPostError::Network)
}

pub fn public_job_document(job: &JobRecord) -> Value {
    let mut request_id = job.request_id.clone();
    if let Some((prefix, rest)) = job.request_id.split_once(':')
        && prefix.starts_with("_project-")
        && prefix.len() == 33
        && prefix[9..].chars().all(|c| c.is_ascii_hexdigit())
    {
        request_id = rest.to_string();
    }
    json!({
        "id":job.id,
        "request_id":request_id,
        "status":job.status,
        "status_url":format!("/v1/jobs/{}",job.id),
        "result_url":if job.status=="succeeded"{Value::String(format!("/v1/jobs/{}/result",job.id))}else{Value::Null},
        "created_at":job.created_at.to_rfc3339(),
        "started_at":job.started_at.map(|v|v.to_rfc3339()),
        "completed_at":job.completed_at.map(|v|v.to_rfc3339()),
        "result_expires_at":job.result_expires_at.map(|v|v.to_rfc3339()),
        "attempts":job.attempt_count,
        "result":if job.status=="succeeded"{json!({"media_type":job.media_type,"filename":job.filename,"bytes":job.artifact_bytes})}else{Value::Null},
        "timings":if job.queue_ms.is_some()&&job.render_ms.is_some(){json!({"queue_ms":job.queue_ms,"render_ms":job.render_ms})}else{Value::Null},
        "error":job.error_code.as_ref().map(|code|json!({"code":code,"message":job.error_message,"retryable":job.error_retryable.unwrap_or(false)})).unwrap_or(Value::Null),
    })
}
pub fn public_job_log_entry(entry: &JobLogEntry) -> Value {
    json!({"seq":entry.seq,"created_at":entry.created_at.to_rfc3339(),"level":entry.level,"event":entry.event,"attempt":entry.attempt,"message":entry.message})
}

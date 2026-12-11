use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

use crate::error::{RenderError, RenderResult};

type HmacSha256 = Hmac<Sha256>;
pub const MAX_BASELINES_PER_PROJECT: i64 = 100;
pub const MAX_BASELINE_BYTES_PER_PROJECT: i64 = 512 * 1024 * 1024;
pub const MAX_PROFILES_PER_PROJECT: i64 = 100;
pub const MAX_PROFILE_BYTES_PER_PROJECT: i64 = 512 * 1024 * 1024;
pub const MAX_SCHEDULES_PER_PROJECT: i64 = 100;
pub const MAX_SCHEDULE_BYTES_PER_PROJECT: i64 = 512 * 1024 * 1024;
pub const MAX_AUDIT_EVENTS: i64 = 100_000;
pub const LIMIT_LEASE_SECONDS: f64 = 15.0 * 60.0;

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_secs())
        .unwrap_or(0) as i64
}
fn now_float() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_secs_f64())
        .unwrap_or(0.0)
}
fn token_hex(bytes: usize) -> String {
    let mut data = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut data);
    hex::encode(data)
}
fn token_urlsafe(bytes: usize) -> String {
    let mut data = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut data);
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, data)
}
fn secure_file(path: &std::path::Path, create: bool) -> RenderResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            RenderError::internal(format!(
                "control database directory could not be created: {e}"
            ))
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        if create && !path.exists() {
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .open(path)
                .map_err(|e| {
                    RenderError::internal(format!("control database could not be created: {e}"))
                })?;
        }
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(
                |e| {
                    RenderError::internal(format!(
                        "control database permissions could not be secured: {e}"
                    ))
                },
            )?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct LimitDecision {
    pub allowed: bool,
    pub reason: Option<String>,
    pub retry_after: Option<i64>,
    pub lease_id: Option<String>,
}
#[derive(Debug, Clone)]
pub struct Identity {
    pub key_id: String,
    pub project_id: String,
    pub scopes: Vec<String>,
    pub rpm: i64,
    pub concurrency: i64,
}
#[derive(Debug, Clone)]
pub struct Lease {
    pub project_id: String,
    pub lease_id: String,
}
#[derive(Debug, Clone)]
pub struct BaselineDocument {
    pub name: String,
    pub sha256: String,
    pub bytes: i64,
    pub updated_at: i64,
}

#[derive(Clone)]
pub struct Metrics {
    inner: Arc<Mutex<(HashMap<String, f64>, HashMap<String, f64>)>>,
}
impl Default for Metrics {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new((HashMap::new(), HashMap::new()))),
        }
    }
}
impl Metrics {
    pub async fn inc(&self, name: &str, value: f64, labels: &[(&str, &str)]) {
        let key = metric_key(name, labels);
        self.inner
            .lock()
            .await
            .0
            .entry(key)
            .and_modify(|v| *v += value)
            .or_insert(value);
    }
    pub async fn gauge(&self, name: &str, value: f64, labels: &[(&str, &str)]) {
        let key = metric_key(name, labels);
        self.inner.lock().await.1.insert(key, value);
    }
    pub async fn prometheus(&self) -> String {
        let values = self.inner.lock().await;
        let mut rows: Vec<(String, f64)> = values
            .0
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .chain(values.1.iter().map(|(k, v)| (k.clone(), *v)))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = String::new();
        for (name, value) in rows {
            out.push_str(&format!("vipercapture_{name} {value}\n"));
        }
        out
    }
}
fn metric_key(name: &str, labels: &[(&str, &str)]) -> String {
    if labels.is_empty() {
        return name.into();
    }
    let mut pairs: Vec<_> = labels.iter().collect();
    pairs.sort();
    let encoded = pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{k}=\"{}\"",
                v.replace('\\', "\\\\")
                    .replace('\n', "\\n")
                    .replace('"', "\\\"")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("{name}{{{encoded}}}")
}

pub struct ControlPlane {
    db: Mutex<Connection>,
    key: [u8; 32],
    key_hash_secret: [u8; 32],
    leases: Mutex<HashMap<String, Vec<String>>>,
}
impl ControlPlane {
    pub fn create(path: PathBuf, encryption_secret: &str) -> RenderResult<Self> {
        secure_file(&path, true)?;
        let connection = Connection::open(&path).map_err(|e| {
            RenderError::internal(format!("control database could not be opened: {e}"))
        })?;
        connection.pragma_update(None, "journal_mode", "WAL").ok();
        connection.pragma_update(None, "foreign_keys", "ON").ok();
        connection.execute_batch(r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, rpm INTEGER NOT NULL,
                concurrency INTEGER NOT NULL, created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS api_keys (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, key_hash BLOB UNIQUE NOT NULL,
                prefix TEXT NOT NULL, name TEXT NOT NULL, scopes TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                revoked_at INTEGER, FOREIGN KEY(project_id) REFERENCES projects(id)
            );
            CREATE TABLE IF NOT EXISTS resources (
                kind TEXT NOT NULL, id TEXT NOT NULL, project_id TEXT NOT NULL,
                created_at INTEGER NOT NULL DEFAULT 0, expires_at INTEGER,
                size_bytes INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(kind, id)
            );
            CREATE TABLE IF NOT EXISTS audit_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT, project_id TEXT, actor TEXT NOT NULL,
                action TEXT NOT NULL, resource TEXT, created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS resources_expiry ON resources(expires_at) WHERE expires_at IS NOT NULL;
            CREATE TABLE IF NOT EXISTS profiles (
                id TEXT NOT NULL, project_id TEXT NOT NULL, payload BLOB NOT NULL,
                updated_at INTEGER NOT NULL, expires_at INTEGER,
                PRIMARY KEY(id, project_id)
            );
            CREATE TABLE IF NOT EXISTS baselines (
                name TEXT NOT NULL, project_id TEXT NOT NULL, body BLOB NOT NULL,
                sha256 TEXT NOT NULL, updated_at INTEGER NOT NULL,
                PRIMARY KEY(name, project_id)
            );
            CREATE TABLE IF NOT EXISTS rate_events (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS rate_events_project_time ON rate_events(project_id, created_at);
            CREATE TABLE IF NOT EXISTS active_leases (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, expires_at REAL NOT NULL
            );
        "#).map_err(|e|RenderError::internal(format!("control database schema could not be created: {e}")))?;
        let digest = Sha256::digest(encryption_secret.as_bytes());
        let mut key = [0u8; 32];
        key.copy_from_slice(&digest);
        let digest = Sha256::digest(
            [
                b"vipercapture-api-key\0".as_slice(),
                encryption_secret.as_bytes(),
            ]
            .concat(),
        );
        let mut key_hash_secret = [0u8; 32];
        key_hash_secret.copy_from_slice(&digest);
        Ok(Self {
            db: Mutex::new(connection),
            key,
            key_hash_secret,
            leases: Mutex::new(HashMap::new()),
        })
    }
    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new((&self.key).into())
    }
    fn encrypt(&self, aad: &str, clear: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce);
        let encrypted = self
            .cipher()
            .encrypt(
                Nonce::from_slice(&nonce),
                aes_gcm::aead::Payload {
                    msg: clear,
                    aad: aad.as_bytes(),
                },
            )
            .expect("AES-GCM encryption cannot fail for valid keys");
        [nonce.to_vec(), encrypted].concat()
    }
    fn decrypt(&self, aad: &str, payload: &[u8]) -> Option<Vec<u8>> {
        if payload.len() <= 28 {
            return None;
        }
        self.cipher()
            .decrypt(
                Nonce::from_slice(&payload[..12]),
                aes_gcm::aead::Payload {
                    msg: &payload[12..],
                    aad: aad.as_bytes(),
                },
            )
            .ok()
    }
    fn key_digest(&self, raw: &str) -> Vec<u8> {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.key_hash_secret)
            .expect("hmac accepts arbitrary keys");
        mac.update(raw.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    pub async fn create_project(
        &self,
        name: &str,
        rpm: i64,
        concurrency: i64,
    ) -> RenderResult<Value> {
        let id = token_hex(12);
        let created = now_seconds();
        let db = self.db.lock().await;
        db.execute(
            "INSERT INTO projects VALUES (?1,?2,?3,?4,?5)",
            params![id, name, rpm, concurrency, created],
        )
        .map_err(|e| RenderError::internal(format!("project could not be created: {e}")))?;
        Ok(
            json!({"id":id,"name":name,"requests_per_minute":rpm,"concurrency":concurrency,"created_at":created}),
        )
    }
    pub async fn list_projects(&self) -> RenderResult<Vec<Value>> {
        let db = self.db.lock().await;
        let mut st = db
            .prepare("SELECT * FROM projects ORDER BY created_at,id")
            .map_err(|e| RenderError::internal(e.to_string()))?;
        let rows = st
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| RenderError::internal(e.to_string()))?;
        let mut output = Vec::new();
        for row in rows {
            let (id, name, rpm, concurrency, created) =
                row.map_err(|e| RenderError::internal(e.to_string()))?;
            output.push(json!({"id":id,"name":name,"requests_per_minute":rpm,"concurrency":concurrency,"created_at":created}));
        }
        Ok(output)
    }
    pub async fn create_key(
        &self,
        project_id: &str,
        name: &str,
        scopes: Vec<String>,
    ) -> RenderResult<Value> {
        let key_id = token_hex(12);
        let prefix = token_hex(4);
        let raw = format!("vcp_{}_{}", prefix, token_urlsafe(32));
        let scopes = if scopes.is_empty() {
            vec![
                "render".into(),
                "jobs".into(),
                "schedules".into(),
                "profiles".into(),
                "baselines".into(),
            ]
        } else {
            scopes
        };
        let digest = self.key_digest(&raw);
        let db = self.db.lock().await;
        let exists: Option<i64> = db
            .query_row(
                "SELECT 1 FROM projects WHERE id=?1",
                params![project_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| RenderError::internal(e.to_string()))?;
        if exists.is_none() {
            return Err(RenderError::new(
                "project_not_found",
                "The project was not found.",
                404,
                false,
            ));
        }
        db.execute("INSERT INTO api_keys(id,project_id,key_hash,prefix,name,scopes,created_at,revoked_at) VALUES (?1,?2,?3,?4,?5,?6,?7,NULL)",params![key_id,project_id,digest,prefix,name,serde_json::to_string(&scopes).unwrap_or_else(|_|"[]".into()),now_seconds()]).map_err(|e|RenderError::internal(e.to_string()))?;
        Ok(
            json!({"id":key_id,"project_id":project_id,"name":name,"prefix":prefix,"scopes":scopes,"api_key":raw}),
        )
    }
    pub async fn revoke_key(&self, key_id: &str) -> RenderResult<bool> {
        let db = self.db.lock().await;
        let changed = db
            .execute(
                "UPDATE api_keys SET revoked_at=?1 WHERE id=?2 AND revoked_at IS NULL",
                params![now_seconds(), key_id],
            )
            .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok(changed == 1)
    }
    pub async fn authenticate(&self, raw: &str) -> RenderResult<Option<Identity>> {
        if raw.is_empty() {
            return Ok(None);
        }
        let digest = self.key_digest(raw);
        let db = self.db.lock().await;
        let row=db.query_row("SELECT k.id,k.project_id,k.scopes,p.rpm,p.concurrency FROM api_keys k JOIN projects p ON p.id=k.project_id WHERE k.key_hash=?1 AND k.revoked_at IS NULL",params![digest],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,i64>(3)?,row.get::<_,i64>(4)?))).optional().map_err(|e|RenderError::internal(e.to_string()))?;
        Ok(
            row.map(|(key_id, project_id, scopes, rpm, concurrency)| Identity {
                key_id,
                project_id,
                scopes: serde_json::from_str(&scopes).unwrap_or_default(),
                rpm,
                concurrency,
            }),
        )
    }

    pub async fn acquire(
        &self,
        identity: &Identity,
        concurrency: bool,
    ) -> RenderResult<LimitDecision> {
        let now = now_float();
        let lease_id = token_hex(16);
        let decision = {
            let db = self.db.lock().await;
            db.execute(
                "DELETE FROM rate_events WHERE created_at<=?1",
                params![now - 60.0],
            )
            .ok();
            db.execute(
                "DELETE FROM active_leases WHERE expires_at<=?1",
                params![now],
            )
            .ok();
            let rpm: i64 = db
                .query_row(
                    "SELECT count(*) FROM rate_events WHERE project_id=?1",
                    params![identity.project_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if rpm >= identity.rpm {
                let oldest: f64 = db
                    .query_row(
                        "SELECT min(created_at) FROM rate_events WHERE project_id=?1",
                        params![identity.project_id],
                        |r| r.get(0),
                    )
                    .unwrap_or(now);
                LimitDecision {
                    allowed: false,
                    reason: Some("rate_limit_exceeded".into()),
                    retry_after: Some(((oldest + 60.0 - now).ceil() as i64).max(1)),
                    lease_id: None,
                }
            } else {
                if concurrency {
                    let active: i64 = db
                        .query_row(
                            "SELECT count(*) FROM active_leases WHERE project_id=?1",
                            params![identity.project_id],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    if active >= identity.concurrency {
                        return Ok(LimitDecision {
                            allowed: false,
                            reason: Some("concurrency_limit_exceeded".into()),
                            retry_after: Some(1),
                            lease_id: None,
                        });
                    }
                }
                db.execute(
                    "INSERT INTO rate_events VALUES (?1,?2,?3)",
                    params![token_hex(16), identity.project_id, now],
                )
                .ok();
                if concurrency {
                    db.execute(
                        "INSERT INTO active_leases VALUES (?1,?2,?3)",
                        params![lease_id, identity.project_id, now + LIMIT_LEASE_SECONDS],
                    )
                    .ok();
                }
                LimitDecision {
                    allowed: true,
                    reason: None,
                    retry_after: None,
                    lease_id: if concurrency {
                        Some(lease_id.clone())
                    } else {
                        None
                    },
                }
            }
        };
        if decision.allowed && decision.lease_id.is_some() {
            self.leases
                .lock()
                .await
                .entry(identity.project_id.clone())
                .or_default()
                .push(lease_id.clone());
        }
        Ok(decision)
    }
    pub async fn acquire_worker(&self, project_id: &str) -> RenderResult<Option<Lease>> {
        let now = now_float();
        let lease_id = token_hex(16);
        let ok = {
            let db = self.db.lock().await;
            db.execute(
                "DELETE FROM active_leases WHERE expires_at<=?1",
                params![now],
            )
            .ok();
            let concurrency: Option<i64> = db
                .query_row(
                    "SELECT concurrency FROM projects WHERE id=?1",
                    params![project_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| RenderError::internal(e.to_string()))?;
            let Some(limit) = concurrency else {
                return Ok(None);
            };
            let active: i64 = db
                .query_row(
                    "SELECT count(*) FROM active_leases WHERE project_id=?1",
                    params![project_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if active >= limit {
                false
            } else {
                db.execute(
                    "INSERT INTO active_leases VALUES (?1,?2,?3)",
                    params![lease_id, project_id, now + LIMIT_LEASE_SECONDS],
                )
                .map_err(|e| RenderError::internal(e.to_string()))?;
                true
            }
        };
        if ok {
            self.leases
                .lock()
                .await
                .entry(project_id.into())
                .or_default()
                .push(lease_id.clone());
            Ok(Some(Lease {
                project_id: project_id.into(),
                lease_id,
            }))
        } else {
            Ok(None)
        }
    }
    pub async fn release(&self, project_id: &str) {
        let lease = self
            .leases
            .lock()
            .await
            .get_mut(project_id)
            .and_then(|leases| {
                if leases.is_empty() {
                    None
                } else {
                    Some(leases.remove(0))
                }
            });
        if let Some(lease) = lease {
            let db = self.db.lock().await;
            db.execute("DELETE FROM active_leases WHERE id=?1", params![lease])
                .ok();
        }
    }
    pub async fn release_lease(&self, lease: Lease) {
        // The in-memory list and the DB rows are two views of the same set:
        // dropping only the DB row would leave a stale id behind for
        // `release()` to pop, and its DELETE would then be a no-op while the
        // real lease lingered until expiry.
        if let Some(leases) = self.leases.lock().await.get_mut(&*lease.project_id) {
            if let Some(pos) = leases.iter().position(|id| id == &lease.lease_id) {
                leases.remove(pos);
            }
        }
        let db = self.db.lock().await;
        db.execute(
            "DELETE FROM active_leases WHERE id=?1",
            params![lease.lease_id],
        )
        .ok();
    }

    pub async fn own(
        &self,
        kind: &str,
        resource_id: &str,
        project_id: &str,
        ttl_seconds: Option<i64>,
    ) -> RenderResult<()> {
        let now = now_seconds();
        let expires = ttl_seconds.map(|ttl| now + ttl);
        let db = self.db.lock().await;
        db.execute("INSERT OR IGNORE INTO resources(kind,id,project_id,created_at,expires_at,size_bytes) VALUES (?1,?2,?3,?4,?5,0)",params![kind,resource_id,project_id,now,expires]).map_err(|e|RenderError::internal(e.to_string()))?;
        Ok(())
    }
    pub async fn disown(
        &self,
        kind: &str,
        resource_id: &str,
        project_id: Option<&str>,
    ) -> RenderResult<bool> {
        let db = self.db.lock().await;
        let changed = if let Some(project_id) = project_id {
            db.execute(
                "DELETE FROM resources WHERE kind=?1 AND id=?2 AND project_id=?3",
                params![kind, resource_id, project_id],
            )
        } else {
            db.execute(
                "DELETE FROM resources WHERE kind=?1 AND id=?2",
                params![kind, resource_id],
            )
        }
        .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok(changed == 1)
    }
    pub async fn owner(&self, kind: &str, resource_id: &str) -> RenderResult<Option<String>> {
        let db = self.db.lock().await;
        db.execute(
            "DELETE FROM resources WHERE expires_at IS NOT NULL AND expires_at<=?1",
            params![now_seconds()],
        )
        .ok();
        db.query_row(
            "SELECT project_id FROM resources WHERE kind=?1 AND id=?2",
            params![kind, resource_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| RenderError::internal(e.to_string()))
    }
    pub async fn is_owner(
        &self,
        kind: &str,
        resource_id: &str,
        project_id: &str,
    ) -> RenderResult<bool> {
        Ok(self.owner(kind, resource_id).await?.as_deref() == Some(project_id))
    }
    pub async fn reserve_schedule(
        &self,
        resource_id: &str,
        project_id: &str,
        size_bytes: i64,
    ) -> RenderResult<()> {
        let db = self.db.lock().await;
        let (count,bytes):(i64,i64)=db.query_row("SELECT count(*),coalesce(sum(size_bytes),0) FROM resources WHERE kind='schedule' AND project_id=?1",params![project_id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap_or((0,0));
        if count + 1 > MAX_SCHEDULES_PER_PROJECT
            || bytes + size_bytes > MAX_SCHEDULE_BYTES_PER_PROJECT
        {
            return Err(RenderError::new("schedule_quota_exceeded","The project schedule storage quota was reached.",403,false).details(json!({"limit_count":MAX_SCHEDULES_PER_PROJECT,"used_count":count,"limit_bytes":MAX_SCHEDULE_BYTES_PER_PROJECT,"used_bytes":bytes})));
        }
        db.execute("INSERT INTO resources(kind,id,project_id,created_at,expires_at,size_bytes) VALUES ('schedule',?1,?2,?3,NULL,?4)",params![resource_id,project_id,now_seconds(),size_bytes]).map_err(|e|RenderError::internal(e.to_string()))?;
        Ok(())
    }
    pub async fn resize_schedule(
        &self,
        resource_id: &str,
        project_id: &str,
        size_bytes: i64,
    ) -> RenderResult<()> {
        let db = self.db.lock().await;
        let existing:Option<i64>=db.query_row("SELECT size_bytes FROM resources WHERE kind='schedule' AND id=?1 AND project_id=?2",params![resource_id,project_id],|r|r.get(0)).optional().map_err(|e|RenderError::internal(e.to_string()))?;
        if existing.is_none() {
            return Err(RenderError::new(
                "schedule_not_found",
                "The schedule was not found.",
                404,
                false,
            ));
        }
        let other:i64=db.query_row("SELECT coalesce(sum(size_bytes),0) FROM resources WHERE kind='schedule' AND project_id=?1 AND id<>?2",params![project_id,resource_id],|r|r.get(0)).unwrap_or(0);
        if other + size_bytes > MAX_SCHEDULE_BYTES_PER_PROJECT {
            return Err(RenderError::new("schedule_quota_exceeded","The project schedule storage quota was reached.",403,false).details(json!({"limit_bytes":MAX_SCHEDULE_BYTES_PER_PROJECT,"used_bytes":other+existing.unwrap_or(0)})));
        }
        db.execute(
            "UPDATE resources SET size_bytes=?1 WHERE kind='schedule' AND id=?2 AND project_id=?3",
            params![size_bytes, resource_id, project_id],
        )
        .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok(())
    }

    pub async fn audit(
        &self,
        project_id: Option<&str>,
        actor: &str,
        action: &str,
        resource: Option<&str>,
    ) -> RenderResult<()> {
        let db = self.db.lock().await;
        db.execute("INSERT INTO audit_events(project_id,actor,action,resource,created_at) VALUES (?1,?2,?3,?4,?5)",params![project_id,actor,action,resource,now_seconds()]).map_err(|e|RenderError::internal(e.to_string()))?;
        db.execute("DELETE FROM audit_events WHERE id < (SELECT id FROM audit_events ORDER BY id DESC LIMIT 1 OFFSET ?1)",params![MAX_AUDIT_EVENTS-1]).ok();
        Ok(())
    }
    pub async fn audits(&self, limit: i64) -> RenderResult<Vec<Value>> {
        let db = self.db.lock().await;
        let mut st=db.prepare("SELECT id,project_id,actor,action,resource,created_at FROM audit_events ORDER BY id DESC LIMIT ?1").map_err(|e|RenderError::internal(e.to_string()))?;
        let rows=st.query_map(params![limit],|row|Ok(json!({"id":row.get::<_,i64>(0)?,"project_id":row.get::<_,Option<String>>(1)?,"actor":row.get::<_,String>(2)?,"action":row.get::<_,String>(3)?,"resource":row.get::<_,Option<String>>(4)?,"created_at":row.get::<_,i64>(5)?}))).map_err(|e|RenderError::internal(e.to_string()))?;
        let mut output = Vec::new();
        for row in rows {
            output.push(row.map_err(|e| RenderError::internal(e.to_string()))?);
        }
        Ok(output)
    }

    fn validate_state(state: &Value) -> RenderResult<Vec<u8>> {
        serde_json::to_vec(state).map_err(|e| {
            RenderError::new(
                "invalid_request",
                format!("storage_state must be serializable: {e}"),
                422,
                false,
            )
        })
    }
    pub async fn put_profile(
        &self,
        project_id: &str,
        profile_id: &str,
        state: &Value,
        ttl: Option<i64>,
        expires_at: Option<i64>,
    ) -> RenderResult<()> {
        let clear = Self::validate_state(state)?;
        let payload = self.encrypt(&format!("{project_id}:{profile_id}"), &clear);
        let now = now_seconds();
        let expires = expires_at.or(ttl.map(|ttl| now + ttl));
        let db = self.db.lock().await;
        db.execute("DELETE FROM profiles WHERE project_id=?1 AND expires_at IS NOT NULL AND expires_at<=?2",params![project_id,now]).ok();
        let (count,bytes):(i64,i64)=db.query_row("SELECT count(*),coalesce(sum(length(payload)),0) FROM profiles WHERE project_id=?1",params![project_id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap_or((0,0));
        let existing: Option<i64> = db
            .query_row(
                "SELECT length(payload) FROM profiles WHERE project_id=?1 AND id=?2",
                params![project_id, profile_id],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let new_count = count + if existing.is_some() { 0 } else { 1 };
        let total = bytes - existing.unwrap_or(0) + payload.len() as i64;
        if new_count > MAX_PROFILES_PER_PROJECT || total > MAX_PROFILE_BYTES_PER_PROJECT {
            return Err(RenderError::new("profile_quota_exceeded","The project profile storage quota was reached.",403,false).details(json!({"limit_count":MAX_PROFILES_PER_PROJECT,"used_count":count,"limit_bytes":MAX_PROFILE_BYTES_PER_PROJECT,"used_bytes":bytes})));
        }
        db.execute(
            "INSERT OR REPLACE INTO profiles VALUES (?1,?2,?3,?4,?5)",
            params![profile_id, project_id, payload, now, expires],
        )
        .map_err(|e| RenderError::internal(e.to_string()))?;
        db.execute("INSERT OR IGNORE INTO resources(kind,id,project_id,created_at,expires_at,size_bytes) VALUES ('profile',?1,?2,?3,?4,0)",params![profile_id,project_id,now,expires]).ok();
        Ok(())
    }
    pub async fn get_profile(
        &self,
        project_id: &str,
        profile_id: &str,
    ) -> RenderResult<Option<Value>> {
        let row = {
            let db = self.db.lock().await;
            let row: Option<(Vec<u8>, Option<i64>)> = db
                .query_row(
                    "SELECT payload,expires_at FROM profiles WHERE id=?1 AND project_id=?2",
                    params![profile_id, project_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| RenderError::internal(e.to_string()))?;
            if row
                .as_ref()
                .is_some_and(|(_, expires)| expires.is_some_and(|v| v <= now_seconds()))
            {
                db.execute(
                    "DELETE FROM profiles WHERE id=?1 AND project_id=?2",
                    params![profile_id, project_id],
                )
                .ok();
                db.execute(
                    "DELETE FROM resources WHERE kind='profile' AND id=?1 AND project_id=?2",
                    params![profile_id, project_id],
                )
                .ok();
                None
            } else {
                row
            }
        };
        let Some((payload, _)) = row else {
            return Ok(None);
        };
        let Some(clear) = self.decrypt(&format!("{project_id}:{profile_id}"), &payload) else {
            return Ok(None);
        };
        serde_json::from_slice(&clear)
            .map(Some)
            .map_err(|e| RenderError::internal(format!("profile could not be decoded: {e}")))
    }
    pub async fn profile_project(&self, profile_id: &str) -> RenderResult<Option<String>> {
        let db = self.db.lock().await;
        db.query_row(
            "SELECT project_id FROM profiles WHERE id=?1 LIMIT 1",
            params![profile_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| RenderError::internal(e.to_string()))
    }
    pub async fn get_profile_any(&self, profile_id: &str) -> RenderResult<Option<Value>> {
        let Some(project) = self.profile_project(profile_id).await? else {
            return Ok(None);
        };
        self.get_profile(&project, profile_id).await
    }
    pub async fn put_profile_any(&self, profile_id: &str, state: &Value) -> RenderResult<bool> {
        // Refreshes the state of a profile created through the API. This is
        // an UPDATE, not a replace: the row keeps its original expires_at —
        // going through put_profile would silently make a TTL'd profile
        // permanent.
        let Some(project_id) = self.profile_project(profile_id).await? else {
            return Ok(false);
        };
        let clear = Self::validate_state(state)?;
        let payload = self.encrypt(&format!("{project_id}:{profile_id}"), &clear);
        let db = self.db.lock().await;
        let changed = db
            .execute(
                "UPDATE profiles SET payload=?1,updated_at=?2 WHERE id=?3 AND project_id=?4",
                params![payload, now_seconds(), profile_id, project_id],
            )
            .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok(changed == 1)
    }
    pub async fn delete_profile(&self, project_id: &str, profile_id: &str) -> RenderResult<bool> {
        let db = self.db.lock().await;
        let changed = db
            .execute(
                "DELETE FROM profiles WHERE id=?1 AND project_id=?2",
                params![profile_id, project_id],
            )
            .map_err(|e| RenderError::internal(e.to_string()))?;
        if changed == 1 {
            db.execute(
                "DELETE FROM resources WHERE kind='profile' AND id=?1 AND project_id=?2",
                params![profile_id, project_id],
            )
            .ok();
        }
        Ok(changed == 1)
    }

    pub async fn put_baseline(
        &self,
        project_id: &str,
        name: &str,
        body: &[u8],
    ) -> RenderResult<(BaselineDocument, bool)> {
        let digest = hex::encode(Sha256::digest(body));
        let now = now_seconds();
        let db = self.db.lock().await;
        let (count, bytes): (i64, i64) = db
            .query_row(
                "SELECT count(*),coalesce(sum(length(body)),0) FROM baselines WHERE project_id=?1",
                params![project_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0, 0));
        let existing: Option<i64> = db
            .query_row(
                "SELECT length(body) FROM baselines WHERE project_id=?1 AND name=?2",
                params![project_id, name],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let new_count = count + if existing.is_some() { 0 } else { 1 };
        let total = bytes - existing.unwrap_or(0) + body.len() as i64;
        if new_count > MAX_BASELINES_PER_PROJECT || total > MAX_BASELINE_BYTES_PER_PROJECT {
            return Err(RenderError::new("baseline_quota_exceeded","The project baseline storage quota was reached.",403,false).details(json!({"limit_count":MAX_BASELINES_PER_PROJECT,"used_count":count,"limit_bytes":MAX_BASELINE_BYTES_PER_PROJECT,"used_bytes":bytes})));
        }
        db.execute(
            "INSERT OR REPLACE INTO baselines VALUES (?1,?2,?3,?4,?5)",
            params![name, project_id, body, digest, now],
        )
        .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok((
            BaselineDocument {
                name: name.into(),
                sha256: digest,
                bytes: body.len() as i64,
                updated_at: now,
            },
            existing.is_none(),
        ))
    }
    pub async fn get_baseline(
        &self,
        project_id: &str,
        name: &str,
    ) -> RenderResult<Option<Vec<u8>>> {
        let db = self.db.lock().await;
        db.query_row(
            "SELECT body FROM baselines WHERE name=?1 AND project_id=?2",
            params![name, project_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| RenderError::internal(e.to_string()))
    }
    pub async fn list_baselines(&self, project_id: &str) -> RenderResult<Vec<BaselineDocument>> {
        let db = self.db.lock().await;
        let mut st=db.prepare("SELECT name,sha256,length(body),updated_at FROM baselines WHERE project_id=?1 ORDER BY name").map_err(|e|RenderError::internal(e.to_string()))?;
        let rows = st
            .query_map(params![project_id], |row| {
                Ok(BaselineDocument {
                    name: row.get(0)?,
                    sha256: row.get(1)?,
                    bytes: row.get(2)?,
                    updated_at: row.get(3)?,
                })
            })
            .map_err(|e| RenderError::internal(e.to_string()))?;
        let mut output = Vec::new();
        for row in rows {
            output.push(row.map_err(|e| RenderError::internal(e.to_string()))?);
        }
        Ok(output)
    }
    pub async fn delete_baseline(&self, project_id: &str, name: &str) -> RenderResult<bool> {
        let db = self.db.lock().await;
        let changed = db
            .execute(
                "DELETE FROM baselines WHERE project_id=?1 AND name=?2",
                params![project_id, name],
            )
            .map_err(|e| RenderError::internal(e.to_string()))?;
        if changed == 1 {
            db.execute(
                "DELETE FROM resources WHERE kind='baseline' AND id=?1 AND project_id=?2",
                params![name, project_id],
            )
            .ok();
        }
        Ok(changed == 1)
    }
}

pub fn validate_control_configuration() -> RenderResult<(bool, String, String, PathBuf)> {
    let admin = std::env::var("VIPERCAPTURE_ADMIN_TOKEN").unwrap_or_default();
    let enabled = !admin.is_empty();
    if enabled && admin.len() < 32 {
        return Err(RenderError::internal(
            "VIPERCAPTURE_ADMIN_TOKEN must contain at least 32 bytes",
        ));
    }
    let secret = std::env::var("VIPERCAPTURE_CONTROL_SECRET").unwrap_or_default();
    if enabled && secret.len() < 32 {
        return Err(RenderError::internal(
            "VIPERCAPTURE_CONTROL_SECRET must contain at least 32 bytes when the control plane is enabled",
        ));
    }
    let database = std::env::var("VIPERCAPTURE_CONTROL_DATABASE").unwrap_or_else(|_| {
        let cache = std::env::var("VIPERCAPTURE_CACHE_DIR")
            .unwrap_or_else(|_| ".vipercapture/cache".into());
        PathBuf::from(cache)
            .parent()
            .unwrap_or_else(|| std::path::Path::new(".vipercapture"))
            .join("control.sqlite3")
            .to_string_lossy()
            .into_owned()
    });
    Ok((enabled, admin, secret, PathBuf::from(database)))
}

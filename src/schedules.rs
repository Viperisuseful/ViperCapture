use crate::async_jobs::{AsyncJobService, JobRecord};
use crate::contract::RenderRequest;
use crate::control_plane::ControlPlane;
use crate::error::{RenderError, RenderResult};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use cron_parser::Schedule;
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ScheduleRecord {
    pub id: String,
    pub name: String,
    pub cron: String,
    pub timezone: String,
    pub enabled: bool,
    pub payload: Vec<u8>,
    pub next_run_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_job_id: Option<String>,
    pub last_error: Option<String>,
    pub pending_attempt: u32,
    pub project_id: Option<String>,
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

pub fn validate_cron(expression: &str, timezone_name: &str) -> RenderResult<()> {
    if expression.is_empty() || expression.len() > 128 || expression.split_whitespace().count() != 5
    {
        return Err(RenderError::new(
            "invalid_schedule",
            "cron must use exactly five fields",
            422,
            false,
        ));
    }
    if timezone_name.is_empty() || timezone_name.len() > 64 {
        return Err(RenderError::new(
            "invalid_schedule",
            "timezone must be a valid IANA time zone",
            422,
            false,
        ));
    }
    if TimeZone::get(timezone_name).is_err() {
        return Err(RenderError::new(
            "invalid_schedule",
            "timezone must be a valid IANA time zone",
            422,
            false,
        ));
    }
    if expression.parse::<Schedule>().is_err() {
        return Err(RenderError::new(
            "invalid_schedule",
            "cron must be a valid five-field cron expression",
            422,
            false,
        ));
    }
    next_run(expression, timezone_name, now())?;
    Ok(())
}
pub fn next_run(
    expression: &str,
    timezone_name: &str,
    after: DateTime<Utc>,
) -> RenderResult<DateTime<Utc>> {
    let zone = TimeZone::get(timezone_name).map_err(|_| {
        RenderError::new(
            "invalid_schedule",
            "timezone must be a valid IANA time zone",
            422,
            false,
        )
    })?;
    let timestamp = Timestamp::from_second(after.timestamp()).map_err(|_| {
        RenderError::new(
            "invalid_schedule",
            "cron time is not representable",
            422,
            false,
        )
    })?;
    let zoned = timestamp.to_zoned_datetime(zone);
    let schedule = expression.parse::<Schedule>().map_err(|_| {
        RenderError::new(
            "invalid_schedule",
            "cron must be a valid five-field cron expression",
            422,
            false,
        )
    })?;
    let next = schedule.next_after(&zoned).ok_or_else(|| {
        RenderError::new(
            "invalid_schedule",
            "cron has no representable future occurrence",
            422,
            false,
        )
    })?;
    DateTime::from_timestamp(next.timestamp().as_second(), 0).ok_or_else(|| {
        RenderError::new(
            "invalid_schedule",
            "cron time is not representable",
            422,
            false,
        )
    })
}
pub fn schedule_cursor(record: &ScheduleRecord) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!("{}\0{}", record.created_at.to_rfc3339(), record.id).as_bytes())
}
pub fn parse_schedule_cursor(value: &str) -> RenderResult<(String, String)> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| {
            RenderError::new(
                "invalid_schedule_cursor",
                "The schedule cursor is invalid.",
                422,
                false,
            )
        })?;
    let text = String::from_utf8(bytes).map_err(|_| {
        RenderError::new(
            "invalid_schedule_cursor",
            "The schedule cursor is invalid.",
            422,
            false,
        )
    })?;
    let Some((created, id)) = text.split_once('\0') else {
        return Err(RenderError::new(
            "invalid_schedule_cursor",
            "The schedule cursor is invalid.",
            422,
            false,
        ));
    };
    if parse_time(created).is_none() || Uuid::parse_str(id).is_err() {
        return Err(RenderError::new(
            "invalid_schedule_cursor",
            "The schedule cursor is invalid.",
            422,
            false,
        ));
    }
    Ok((created.into(), id.into()))
}

fn row_schedule(
    row: &rusqlite::Row<'_>,
    include_payload: bool,
) -> rusqlite::Result<ScheduleRecord> {
    let mut index = 0;
    let id: String = row.get(index)?;
    index += 1;
    let name: String = row.get(index)?;
    index += 1;
    let cron: String = row.get(index)?;
    index += 1;
    let timezone: String = row.get(index)?;
    index += 1;
    let enabled: bool = row.get::<_, i64>(index)? != 0;
    index += 1;
    let payload = if include_payload {
        let value: Vec<u8> = row.get(index)?;
        value
    } else {
        Vec::new()
    };
    index += 1;
    let next_run_at = parse_time(&row.get::<_, String>(index)?).unwrap_or_else(now);
    index += 1;
    let pending_run_at: Option<String> = row.get(index)?;
    index += 1;
    let _ = pending_run_at;
    let pending_attempt = row.get::<_, i64>(index)? as u32;
    index += 1;
    let last_run_at = row
        .get::<_, Option<String>>(index)?
        .and_then(|v| parse_time(&v));
    index += 1;
    let last_job_id = row.get(index)?;
    index += 1;
    let last_error = row.get(index)?;
    index += 1;
    let created_at = parse_time(&row.get::<_, String>(index)?).unwrap_or_else(now);
    index += 1;
    let updated_at = parse_time(&row.get::<_, String>(index)?).unwrap_or_else(now);
    index += 1;
    let project_id = row.get(index)?;
    Ok(ScheduleRecord {
        id,
        name,
        cron,
        timezone,
        enabled,
        payload,
        next_run_at,
        created_at,
        updated_at,
        last_run_at,
        last_job_id,
        last_error,
        pending_attempt,
        project_id,
    })
}
const SCHEDULE_COLUMNS: &str = "id,name,cron,timezone,enabled,payload,next_run_at,pending_run_at,pending_attempt,last_run_at,last_job_id,last_error,created_at,updated_at,project_id";

#[derive(Clone)]
pub struct ScheduleService {
    db: Arc<Mutex<Connection>>,
    jobs: AsyncJobService,
    control: Option<Arc<ControlPlane>>,
}
impl ScheduleService {
    pub async fn create(
        path: PathBuf,
        jobs: AsyncJobService,
        control: Option<Arc<ControlPlane>>,
    ) -> RenderResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                RenderError::internal(format!(
                    "schedule database directory could not be created: {e}"
                ))
            })?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(parent) = path.parent() {
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let connection = Connection::open(&path).map_err(|e| {
            RenderError::internal(format!("schedule database could not be opened: {e}"))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        connection.pragma_update(None, "journal_mode", "WAL").ok();
        connection.pragma_update(None, "synchronous", "FULL").ok();
        connection.pragma_update(None, "secure_delete", "ON").ok();
        connection.execute_batch(r#"
            CREATE TABLE IF NOT EXISTS schedules (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                cron TEXT NOT NULL,
                timezone TEXT NOT NULL,
                enabled INTEGER NOT NULL,
                payload BLOB NOT NULL,
                next_run_at TEXT NOT NULL,
                pending_run_at TEXT,
                pending_attempt INTEGER NOT NULL DEFAULT 0,
                last_run_at TEXT,
                last_job_id TEXT,
                last_error TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                project_id TEXT
            );
            CREATE INDEX IF NOT EXISTS schedules_due_idx ON schedules(enabled,next_run_at);
            CREATE INDEX IF NOT EXISTS schedules_project_list_idx ON schedules(project_id,created_at,id);
        "#).map_err(|e|RenderError::internal(format!("schedule database schema could not be created: {e}")))?;
        Ok(Self {
            db: Arc::new(Mutex::new(connection)),
            jobs,
            control,
        })
    }
    pub fn start(self) {
        tokio::spawn(async move {
            loop {
                let _ = self.run_due(None).await;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    }
    fn encrypt(&self, schedule_id: &str, request: &RenderRequest) -> Vec<u8> {
        self.jobs.cipher().encrypt(schedule_id, request)
    }
    fn decrypt(&self, record: &ScheduleRecord) -> RenderResult<RenderRequest> {
        let dummy = JobRecord {
            id: record.id.clone(),
            request_id: String::new(),
            status: String::new(),
            payload: Some(record.payload.clone()),
            attempt_count: 0,
            available_at: now(),
            queue_expires_at: now(),
            created_at: now(),
            idempotency_key: None,
            request_fingerprint: None,
            webhook_payload: None,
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
        self.jobs.cipher().decrypt(&dummy)
    }
    pub fn payload_size(&self, schedule_id: &str, request: &RenderRequest) -> usize {
        self.encrypt(schedule_id, request).len()
    }

    pub async fn create_schedule(
        &self,
        name: &str,
        cron: &str,
        timezone: &str,
        enabled: bool,
        render: &RenderRequest,
        schedule_id: Option<String>,
        project_id: Option<String>,
    ) -> RenderResult<ScheduleRecord> {
        validate_cron(cron, timezone)?;
        let now = now();
        let id = schedule_id.unwrap_or_else(|| Uuid::new_v4().to_string());
        let record = ScheduleRecord {
            id: id.clone(),
            name: name.into(),
            cron: cron.into(),
            timezone: timezone.into(),
            enabled,
            payload: self.encrypt(&id, render),
            next_run_at: next_run(cron, timezone, now)?,
            created_at: now,
            updated_at: now,
            last_run_at: None,
            last_job_id: None,
            last_error: None,
            pending_attempt: 0,
            project_id,
        };
        let db = self.db.lock().await;
        db.execute("INSERT INTO schedules(id,name,cron,timezone,enabled,payload,next_run_at,pending_run_at,pending_attempt,last_run_at,last_job_id,last_error,created_at,updated_at,project_id) VALUES(?1,?2,?3,?4,?5,?6,?7,NULL,0,NULL,NULL,NULL,?8,?9,?10)",
            params![record.id,record.name,record.cron,record.timezone,if record.enabled{1}else{0},record.payload,time_text(record.next_run_at),time_text(record.created_at),time_text(record.updated_at),record.project_id]).map_err(|e|RenderError::internal(format!("schedule could not be created: {e}")))?;
        Ok(record)
    }
    pub async fn get(&self, id: &str) -> RenderResult<Option<ScheduleRecord>> {
        let db = self.db.lock().await;
        let query = format!("SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE id=?1");
        db.query_row(&query, params![id], |row| row_schedule(row, true))
            .optional()
            .map_err(|e| RenderError::internal(format!("schedule lookup failed: {e}")))
    }
    pub async fn list(
        &self,
        limit: usize,
        after: Option<&str>,
        project_id: Option<&str>,
    ) -> RenderResult<Vec<ScheduleRecord>> {
        let cursor = after.map(parse_schedule_cursor).transpose()?;
        let db = self.db.lock().await;
        let mut sql = format!("SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE 1=1");
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(project) = project_id {
            sql.push_str(" AND project_id=?");
            values.push(project.to_string().into());
        }
        if let Some((created, id)) = cursor {
            sql.push_str(" AND (created_at>? OR (created_at=? AND id>?))");
            values.push(created.clone().into());
            values.push(created.into());
            values.push(id.into());
        }
        sql.push_str(" ORDER BY created_at,id LIMIT ?");
        values.push((limit as i64).into());
        let mut st = db
            .prepare(&sql)
            .map_err(|e| RenderError::internal(e.to_string()))?;
        let rows = st
            .query_map(rusqlite::params_from_iter(values), |row| {
                row_schedule(row, false)
            })
            .map_err(|e| RenderError::internal(e.to_string()))?;
        let mut output = Vec::new();
        for row in rows {
            output.push(row.map_err(|e| RenderError::internal(e.to_string()))?);
        }
        Ok(output)
    }
    pub async fn update(
        &self,
        record: &ScheduleRecord,
        name: Option<String>,
        cron: Option<String>,
        timezone: Option<String>,
        enabled: Option<bool>,
        render: Option<RenderRequest>,
    ) -> RenderResult<ScheduleRecord> {
        let name = name.unwrap_or_else(|| record.name.clone());
        let cron = cron.unwrap_or_else(|| record.cron.clone());
        let timezone = timezone.unwrap_or_else(|| record.timezone.clone());
        validate_cron(&cron, &timezone)?;
        let enabled = enabled.unwrap_or(record.enabled);
        let now = now();
        let changed_clock =
            enabled && !record.enabled || cron != record.cron || timezone != record.timezone;
        let payload = if let Some(render) = render {
            self.encrypt(&record.id, &render)
        } else {
            record.payload.clone()
        };
        let next = if changed_clock {
            next_run(&cron, &timezone, now)?
        } else {
            record.next_run_at
        };
        let db = self.db.lock().await;
        let changed=db.execute("UPDATE schedules SET name=?2,cron=?3,timezone=?4,enabled=?5,payload=?6,next_run_at=?7,pending_run_at=CASE WHEN ?5=0 THEN NULL ELSE pending_run_at END,pending_attempt=CASE WHEN ?5=0 THEN 0 ELSE pending_attempt END,updated_at=?8 WHERE id=?1 AND updated_at=?9",
            params![record.id,name,cron,timezone,if enabled{1}else{0},payload,time_text(next),time_text(now),time_text(record.updated_at)]).map_err(|e|RenderError::internal(e.to_string()))?;
        if changed != 1 {
            return Err(RenderError::new(
                "schedule_conflict",
                "The schedule changed while it was being updated.",
                409,
                true,
            ));
        }
        drop(db);
        self.get(&record.id).await?.ok_or_else(|| {
            RenderError::new(
                "schedule_not_found",
                "The schedule was not found.",
                404,
                false,
            )
        })
    }
    pub async fn delete(&self, id: &str) -> RenderResult<bool> {
        let db = self.db.lock().await;
        let changed = db
            .execute("DELETE FROM schedules WHERE id=?1", params![id])
            .map_err(|e| RenderError::internal(e.to_string()))?;
        Ok(changed == 1)
    }

    async fn claim_due(
        &self,
        current: DateTime<Utc>,
    ) -> RenderResult<Vec<(ScheduleRecord, DateTime<Utc>)>> {
        let rows = {
            let db = self.db.lock().await;
            let query = format!(
                "SELECT {SCHEDULE_COLUMNS} FROM schedules WHERE pending_run_at IS NOT NULL OR (enabled=1 AND next_run_at<=?1) ORDER BY COALESCE(pending_run_at,next_run_at) LIMIT 100"
            );
            let mut st = db
                .prepare(&query)
                .map_err(|e| RenderError::internal(e.to_string()))?;
            let rows = st
                .query_map(params![time_text(current)], |row| {
                    let record = row_schedule(row, true)?;
                    let pending: Option<String> = row.get(7)?;
                    Ok((record, pending))
                })
                .map_err(|e| RenderError::internal(e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| RenderError::internal(e.to_string()))?);
            }
            out
        };
        let mut claimed = Vec::new();
        for (record, pending) in rows {
            let due_at = pending
                .as_ref()
                .and_then(|v| parse_time(&v))
                .unwrap_or(record.next_run_at);
            if pending.is_some() {
                claimed.push((record, due_at));
                continue;
            }
            let following = next_run(&record.cron, &record.timezone, current)
                .unwrap_or(current + chrono::Duration::minutes(1));
            let db = self.db.lock().await;
            let changed=db.execute("UPDATE schedules SET next_run_at=?2,pending_run_at=?3,pending_attempt=0,last_run_at=?3,last_error=NULL,updated_at=?4 WHERE id=?1 AND next_run_at=?3",params![record.id,time_text(following),time_text(due_at),time_text(current)]).unwrap_or(0);
            if changed == 1 {
                claimed.push((record, due_at));
            }
        }
        Ok(claimed)
    }
    async fn claim_is_current(&self, id: &str, due_at: DateTime<Utc>, attempt: u32) -> bool {
        let db = self.db.lock().await;
        db.query_row("SELECT 1 FROM schedules WHERE id=?1 AND enabled=1 AND pending_run_at=?2 AND pending_attempt=?3",params![id,time_text(due_at),attempt as i64],|_|Ok(())).optional().ok().flatten().is_some()
    }
    async fn record_result(&self, id: &str, job_id: Option<&str>, error: Option<&str>) {
        let db = self.db.lock().await;
        db.execute("UPDATE schedules SET pending_run_at=NULL,pending_attempt=0,last_job_id=?2,last_error=?3,updated_at=?4 WHERE id=?1",params![id,job_id,error,time_text(now())]).ok();
    }
    async fn retry_occurrence(&self, id: &str, due_at: DateTime<Utc>, error: &str) {
        let db = self.db.lock().await;
        db.execute(
            "UPDATE schedules SET last_error=?2,updated_at=?3 WHERE id=?1 AND pending_run_at=?4",
            params![id, error, time_text(now()), time_text(due_at)],
        )
        .ok();
    }
    async fn advance_occurrence_attempt(&self, id: &str, due_at: DateTime<Utc>, expected: u32) {
        let db = self.db.lock().await;
        db.execute("UPDATE schedules SET pending_attempt=pending_attempt+1,updated_at=?2 WHERE id=?1 AND pending_run_at=?3 AND pending_attempt=?4",params![id,time_text(now()),time_text(due_at),expected as i64]).ok();
    }

    pub async fn run_due(&self, current: Option<DateTime<Utc>>) -> RenderResult<usize> {
        let current = current.unwrap_or_else(now);
        let claimed = self.claim_due(current).await?;
        for (record, due_at) in &claimed {
            let result = self.run_occurrence(record, *due_at).await;
            if let Err(error) = result {
                if error.retryable {
                    self.retry_occurrence(&record.id, *due_at, &error.code)
                        .await;
                } else {
                    self.record_result(&record.id, None, Some(&error.code))
                        .await;
                }
            }
        }
        Ok(claimed.len())
    }
    async fn run_occurrence(
        &self,
        record: &ScheduleRecord,
        due_at: DateTime<Utc>,
    ) -> RenderResult<()> {
        if !self
            .claim_is_current(&record.id, due_at, record.pending_attempt)
            .await
        {
            return Ok(());
        }
        let Some(current_record) = self.get(&record.id).await? else {
            return Ok(());
        };
        if current_record.pending_attempt != record.pending_attempt {
            return Ok(());
        }
        let render = match self.decrypt(&current_record) {
            Ok(render) => render,
            Err(error) => {
                self.record_result(&record.id, None, Some(&error.code))
                    .await;
                return Ok(());
            }
        };
        let mut request_id = format!("_schedule-{}-{}", record.id, due_at.timestamp());
        if record.pending_attempt > 0 {
            request_id.push_str(&format!("-retry-{}", record.pending_attempt));
        }
        if let Some(project) = record.project_id.as_deref() {
            request_id = format!("_project-{project}:{request_id}");
        }
        let job = self
            .jobs
            .submit(&render, &request_id, Some(&request_id), None)
            .await?;
        if job.status == "expired" && job.attempt_count == 0 {
            self.advance_occurrence_attempt(&record.id, due_at, record.pending_attempt)
                .await;
            return Ok(());
        }
        if let (Some(control), Some(project)) = (self.control.clone(), record.project_id.as_deref())
        {
            control
                .own("job", &job.id, project, Some(86400 + 3600 + 900))
                .await?;
        }
        self.record_result(&record.id, Some(&job.id), None).await;
        Ok(())
    }
}

pub fn public_schedule_document(record: &ScheduleRecord) -> Value {
    json!({
        "id":record.id,"name":record.name,"cron":record.cron,"timezone":record.timezone,"enabled":record.enabled,
        "next_run_at":record.next_run_at.to_rfc3339(),"last_run_at":record.last_run_at.map(|v|v.to_rfc3339()),"last_job_id":record.last_job_id,"last_error":record.last_error,"created_at":record.created_at.to_rfc3339(),"updated_at":record.updated_at.to_rfc3339(),
    })
}

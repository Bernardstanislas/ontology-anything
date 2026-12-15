use bytes::Bytes;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, RwLock, Semaphore};
use tracing::{info, warn};
use uuid::Uuid;

use crate::error::{EngineError, Result};
use crate::schema::OutputFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Preprocessing,
    Extracting,
    Merging,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Preprocessing => "preprocessing",
            JobState::Extracting => "extracting",
            JobState::Merging => "merging",
            JobState::Completed => "completed",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            JobState::Completed | JobState::Failed | JobState::Cancelled
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobStatus {
    pub job_id: String,
    pub status: JobState,
    pub progress: f32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

struct JobRecord {
    status: JobStatus,
    result: Option<Bytes>,
    output_format: OutputFormat,
    spool_path: Option<PathBuf>,
    cancel_tx: Option<tokio::sync::oneshot::Sender<()>>,
    tx: broadcast::Sender<JobStatus>,
    completed_at: Option<Instant>,
}

pub struct JobManager {
    jobs: RwLock<HashMap<String, JobRecord>>,
    spool_dir: PathBuf,
    worker_semaphore: Arc<Semaphore>,
    max_queued_jobs: usize,
    ttl: Duration,
}

fn active_job_count(jobs: &HashMap<String, JobRecord>) -> usize {
    jobs.values()
        .filter(|r| !r.status.status.is_terminal())
        .count()
}

impl JobManager {
    pub fn new(
        max_concurrent_jobs: usize,
        max_queued_jobs: usize,
        ttl_secs: u64,
        spool_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let dir = match spool_dir {
            Some(d) => {
                std::fs::create_dir_all(&d)
                    .map_err(|e| EngineError::Internal(format!("create spool dir failed: {e}")))?;
                d
            }
            None => {
                let d = std::env::temp_dir().join(format!("ontology-spool-{}", Uuid::new_v4()));
                std::fs::create_dir_all(&d)
                    .map_err(|e| EngineError::Internal(format!("create spool dir failed: {e}")))?;
                d
            }
        };

        Ok(Self {
            jobs: RwLock::new(HashMap::new()),
            spool_dir: dir,
            worker_semaphore: Arc::new(Semaphore::new(max_concurrent_jobs.max(1))),
            max_queued_jobs: max_queued_jobs.max(1),
            ttl: Duration::from_secs(ttl_secs.max(1)),
        })
    }

    pub fn spool_dir(&self) -> &Path {
        &self.spool_dir
    }

    pub fn allocate_spool_path(&self, job_id: &str) -> PathBuf {
        self.spool_dir.join(format!("{job_id}.spool"))
    }

    pub fn worker_semaphore(&self) -> Arc<Semaphore> {
        self.worker_semaphore.clone()
    }

    pub fn max_queued_jobs(&self) -> usize {
        self.max_queued_jobs
    }

    /// Number of non-terminal (queued/running) jobs currently tracked.
    pub async fn active_jobs(&self) -> usize {
        let jobs = self.jobs.read().await;
        active_job_count(&jobs)
    }

    /// Fast capacity check before writing an incoming upload to disk.
    pub async fn can_accept(&self) -> bool {
        self.active_jobs().await < self.max_queued_jobs
    }

    pub async fn create_job(
        &self,
        job_id: String,
        spool_path: PathBuf,
        output_format: OutputFormat,
    ) -> Result<(JobStatus, tokio::sync::oneshot::Receiver<()>)> {
        let mut jobs = self.jobs.write().await;
        if active_job_count(&jobs) >= self.max_queued_jobs {
            return Err(EngineError::TooManyRequests(format!(
                "async job queue capacity ({}) exceeded; retry later",
                self.max_queued_jobs
            )));
        }

        let now = Utc::now();
        let status = JobStatus {
            job_id: job_id.clone(),
            status: JobState::Queued,
            progress: 0.0,
            message: "job queued".to_string(),
            error: None,
            created_at: now,
            updated_at: now,
        };
        let (tx, _) = broadcast::channel(32);
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let _ = tx.send(status.clone());

        let record = JobRecord {
            status: status.clone(),
            result: None,
            output_format,
            spool_path: Some(spool_path),
            cancel_tx: Some(cancel_tx),
            tx,
            completed_at: None,
        };

        jobs.insert(job_id, record);
        Ok((status, cancel_rx))
    }

    pub async fn update_progress(
        &self,
        job_id: &str,
        state: JobState,
        progress: f32,
        message: impl Into<String>,
    ) {
        let mut jobs = self.jobs.write().await;
        if let Some(rec) = jobs.get_mut(job_id) {
            if rec.status.status.is_terminal() {
                return;
            }
            rec.status.status = state;
            rec.status.progress = progress.clamp(0.0, 1.0);
            rec.status.message = message.into();
            rec.status.updated_at = Utc::now();
            let _ = rec.tx.send(rec.status.clone());
        }
    }

    pub async fn complete_job(&self, job_id: &str, result: Value) {
        let bytes = Bytes::from(serde_json::to_vec(&result).unwrap_or_default());
        self.complete_job_bytes(job_id, bytes).await;
    }

    pub async fn complete_job_bytes(&self, job_id: &str, result: Bytes) {
        let mut spool_to_remove = None;
        {
            let mut jobs = self.jobs.write().await;
            if let Some(rec) = jobs.get_mut(job_id) {
                if rec.status.status == JobState::Cancelled {
                    spool_to_remove = rec.spool_path.take();
                } else {
                    rec.status.status = JobState::Completed;
                    rec.status.progress = 1.0;
                    rec.status.message = "extraction completed".to_string();
                    rec.status.updated_at = Utc::now();
                    rec.result = Some(result);
                    rec.cancel_tx = None;
                    rec.completed_at = Some(Instant::now());
                    spool_to_remove = rec.spool_path.take();
                    let _ = rec.tx.send(rec.status.clone());
                }
            }
        }
        remove_spool_file(spool_to_remove);
    }

    pub async fn fail_job(&self, job_id: &str, error: String) {
        let mut spool_to_remove = None;
        {
            let mut jobs = self.jobs.write().await;
            if let Some(rec) = jobs.get_mut(job_id) {
                if !rec.status.status.is_terminal() {
                    rec.status.status = JobState::Failed;
                    rec.status.message = "extraction failed".to_string();
                    rec.status.error = Some(error);
                    rec.status.updated_at = Utc::now();
                    rec.cancel_tx = None;
                    rec.completed_at = Some(Instant::now());
                    let _ = rec.tx.send(rec.status.clone());
                }
                spool_to_remove = rec.spool_path.take();
            }
        }
        remove_spool_file(spool_to_remove);
    }

    pub async fn cancel_job(&self, job_id: &str) -> Result<JobStatus> {
        let (status, spool_to_remove) = {
            let mut jobs = self.jobs.write().await;
            let rec = jobs
                .get_mut(job_id)
                .ok_or_else(|| EngineError::NotFound(format!("job '{job_id}' not found")))?;

            if !rec.status.status.is_terminal() {
                if let Some(tx) = rec.cancel_tx.take() {
                    let _ = tx.send(());
                }
                rec.status.status = JobState::Cancelled;
                rec.status.message = "job cancelled by client".to_string();
                rec.status.updated_at = Utc::now();
                rec.completed_at = Some(Instant::now());
                let _ = rec.tx.send(rec.status.clone());
            }
            let spool = rec.spool_path.take();
            (rec.status.clone(), spool)
        };
        remove_spool_file(spool_to_remove);
        Ok(status)
    }

    pub async fn get_status(&self, job_id: &str) -> Result<JobStatus> {
        let jobs = self.jobs.read().await;
        jobs.get(job_id)
            .map(|r| r.status.clone())
            .ok_or_else(|| EngineError::NotFound(format!("job '{job_id}' not found")))
    }

    pub async fn get_result_bytes(&self, job_id: &str) -> Result<(Bytes, OutputFormat)> {
        let jobs = self.jobs.read().await;
        let rec = jobs
            .get(job_id)
            .ok_or_else(|| EngineError::NotFound(format!("job '{job_id}' not found")))?;
        match rec.status.status {
            JobState::Completed => {
                let bytes = rec.result.clone().ok_or_else(|| {
                    EngineError::Internal("completed job missing result".to_string())
                })?;
                Ok((bytes, rec.output_format))
            }
            JobState::Failed => Err(EngineError::UnprocessableEntity(
                rec.status
                    .error
                    .clone()
                    .unwrap_or_else(|| "job failed".to_string()),
            )),
            JobState::Cancelled => Err(EngineError::UnprocessableEntity(
                "job was cancelled".to_string(),
            )),
            _ => Err(EngineError::BadRequest(format!(
                "job '{job_id}' is not completed yet (status: {})",
                rec.status.status.as_str()
            ))),
        }
    }

    pub async fn get_result(&self, job_id: &str) -> Result<Value> {
        let (bytes, _) = self.get_result_bytes(job_id).await?;
        serde_json::from_slice(&bytes)
            .map_err(|e| EngineError::Internal(format!("stored job result is not valid JSON: {e}")))
    }

    pub async fn subscribe(
        &self,
        job_id: &str,
    ) -> Result<(JobStatus, broadcast::Receiver<JobStatus>)> {
        let jobs = self.jobs.read().await;
        let rec = jobs
            .get(job_id)
            .ok_or_else(|| EngineError::NotFound(format!("job '{job_id}' not found")))?;
        Ok((rec.status.clone(), rec.tx.subscribe()))
    }

    /// Removes expired terminal jobs and any lingering spool files.
    pub async fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let mut to_remove_spools = Vec::new();
        let removed_count = {
            let mut jobs = self.jobs.write().await;
            let expired_ids: Vec<String> = jobs
                .iter()
                .filter_map(|(id, rec)| {
                    rec.completed_at
                        .filter(|t| now.duration_since(*t) >= self.ttl)
                        .map(|_| id.clone())
                })
                .collect();

            for id in &expired_ids {
                if let Some(mut rec) = jobs.remove(id) {
                    if let Some(p) = rec.spool_path.take() {
                        to_remove_spools.push(p);
                    }
                }
            }
            expired_ids.len()
        };

        for p in to_remove_spools {
            remove_spool_file(Some(p));
        }
        if removed_count > 0 {
            info!(removed = removed_count, "cleaned up expired jobs");
        }
        removed_count
    }
}

pub fn remove_spool_file(path: Option<PathBuf>) {
    if let Some(p) = path {
        if p.exists() {
            if let Err(e) = std::fs::remove_file(&p) {
                warn!(path = %p.display(), error = %e, "failed to remove spool file");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn queue_limit_enforced_and_slots_recovered_on_terminal_states() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = JobManager::new(2, 2, 60, Some(dir.path().to_path_buf())).unwrap();
        assert!(mgr.can_accept().await);
        assert_eq!(mgr.active_jobs().await, 0);

        let sp1 = mgr.allocate_spool_path("j1");
        let sp2 = mgr.allocate_spool_path("j2");
        let sp3 = mgr.allocate_spool_path("j3");
        std::fs::write(&sp1, b"a").unwrap();
        std::fs::write(&sp2, b"b").unwrap();

        mgr.create_job("j1".into(), sp1.clone(), OutputFormat::PropertyGraph)
            .await
            .unwrap();
        mgr.create_job("j2".into(), sp2.clone(), OutputFormat::Turtle)
            .await
            .unwrap();
        assert_eq!(mgr.active_jobs().await, 2);
        assert!(!mgr.can_accept().await);

        let err = mgr
            .create_job("j3".into(), sp3.clone(), OutputFormat::Mermaid)
            .await
            .unwrap_err();
        assert!(
            matches!(err, EngineError::TooManyRequests(_)),
            "expected TooManyRequests, got {err:?}"
        );

        // Complete j1 -> frees one slot and deletes sp1
        mgr.complete_job_bytes("j1", Bytes::from_static(br#"{"entities":[]}"#))
            .await;
        assert!(!sp1.exists());
        assert_eq!(mgr.active_jobs().await, 1);
        assert!(mgr.can_accept().await);

        // Create j3 now succeeds
        std::fs::write(&sp3, b"c").unwrap();
        mgr.create_job("j3".into(), sp3.clone(), OutputFormat::Mermaid)
            .await
            .unwrap();
        assert_eq!(mgr.active_jobs().await, 2);
        assert!(!mgr.can_accept().await);

        // Fail j2 -> frees one slot and deletes sp2
        mgr.fail_job("j2", "boom".into()).await;
        assert!(!sp2.exists());
        assert_eq!(mgr.active_jobs().await, 1);
        assert!(mgr.can_accept().await);

        // Cancel j3 -> frees remaining slot and deletes sp3
        let st = mgr.cancel_job("j3").await.unwrap();
        assert_eq!(st.status, JobState::Cancelled);
        assert!(!sp3.exists());
        assert_eq!(mgr.active_jobs().await, 0);
        assert!(mgr.can_accept().await);
    }

    #[tokio::test]
    async fn bytes_and_output_format_roundtrip_and_compat_get_result() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = JobManager::new(1, 4, 60, Some(dir.path().to_path_buf())).unwrap();

        let sp = mgr.allocate_spool_path("fmt1");
        std::fs::write(&sp, b"payload").unwrap();
        mgr.create_job("fmt1".into(), sp.clone(), OutputFormat::Turtle)
            .await
            .unwrap();

        let payload = Bytes::from(
            serde_json::to_vec(&json!({
                "format": "turtle",
                "media_type": "text/turtle",
                "content": "@prefix ex: <urn:example:> .\n"
            }))
            .unwrap(),
        );
        mgr.complete_job_bytes("fmt1", payload.clone()).await;

        let (got_bytes, got_fmt) = mgr.get_result_bytes("fmt1").await.unwrap();
        assert_eq!(got_bytes, payload);
        assert_eq!(got_fmt, OutputFormat::Turtle);

        let val = mgr.get_result("fmt1").await.unwrap();
        assert_eq!(val["format"], "turtle");
        assert!(!sp.exists());
    }

    #[tokio::test]
    async fn ttl_expiration_removes_job_and_lingering_spool_file() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = JobManager::new(1, 4, 1, Some(dir.path().to_path_buf())).unwrap();

        let sp = mgr.allocate_spool_path("exp1");
        std::fs::write(&sp, b"lingering").unwrap();
        mgr.create_job("exp1".into(), sp.clone(), OutputFormat::JsonLd)
            .await
            .unwrap();
        mgr.complete_job_bytes("exp1", Bytes::from_static(br#"{"@graph":[]}"#))
            .await;

        // Re-create a lingering spool file and re-attach to verify cleanup_expired removes it too.
        std::fs::write(&sp, b"lingering").unwrap();
        {
            let mut jobs = mgr.jobs.write().await;
            let rec = jobs.get_mut("exp1").unwrap();
            rec.spool_path = Some(sp.clone());
            rec.completed_at = Some(Instant::now() - Duration::from_secs(5));
        }

        let removed = mgr.cleanup_expired().await;
        assert_eq!(removed, 1);
        assert!(!sp.exists());
        assert!(matches!(
            mgr.get_status("exp1").await,
            Err(EngineError::NotFound(_))
        ));
    }
}

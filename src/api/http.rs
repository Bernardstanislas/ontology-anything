use axum::extract::{DefaultBodyLimit, Multipart, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::json;
use std::any::Any;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tower_http::catch_panic::CatchPanicLayer;
use uuid::Uuid;

use crate::api::OntologyEngine;
use crate::error::{EngineError, Result};
use crate::jobs::remove_spool_file;
use crate::metrics::EngineMetrics;
use crate::schema::{ExtractionOptions, OutputFormat};

pub fn router(engine: Arc<OntologyEngine>) -> Router {
    let guard = panic_guard(engine.metrics.clone());
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics))
        .route("/v1/strategies", get(list_strategies))
        .route("/v1/verifiers", get(list_verifiers))
        .route("/v1/ontology/extract", post(extract_sync))
        .route("/v1/ontology/jobs", post(submit_job))
        .route("/v1/ontology/jobs/{job_id}", get(get_job_status))
        .route("/v1/ontology/jobs/{job_id}", delete(cancel_job))
        .route("/v1/ontology/jobs/{job_id}/result", get(get_job_result))
        .layer(DefaultBodyLimit::disable())
        .layer(guard)
        .with_state(engine)
}

/// Last safety net: a panic in any handler is answered with the API's usual JSON error
/// body (`ENGINE_PANIC`, 422) instead of a dropped connection, and counted.
/// Extraction panics are already caught inside the engine with more detail.
pub fn panic_guard(
    metrics: Arc<EngineMetrics>,
) -> CatchPanicLayer<impl Fn(Box<dyn Any + Send + 'static>) -> Response + Clone> {
    CatchPanicLayer::custom(move |_payload: Box<dyn Any + Send + 'static>| {
        metrics
            .panics_caught
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::error!("HTTP handler panicked; answered as an engine bug (422)");
        EngineError::EnginePanic(
            "the server crashed while handling this request; this is an engine bug, \
             please report it"
                .to_string(),
        )
        .into_response()
    })
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, Json(json!({ "status": "ok" })))
}

async fn readyz(State(engine): State<Arc<OntologyEngine>>) -> impl IntoResponse {
    let default_provider = engine.providers.read().unwrap().default_name().to_string();
    (
        StatusCode::OK,
        Json(json!({
            "status": "ready",
            "default_provider": default_provider,
            "cache_entries": engine.cache.len()
        })),
    )
}

/// Every extraction strategy the server can run, custom ones first.
async fn list_strategies(State(engine): State<Arc<OntologyEngine>>) -> impl IntoResponse {
    let strategies = engine.list_strategies();
    let default = strategies
        .iter()
        .find(|s| s.default)
        .map(|s| s.name.clone());
    (
        StatusCode::OK,
        Json(json!({ "default": default, "strategies": strategies })),
    )
}

/// Every evidence verifier the server can run (`exact`, `fuzzy`, `off`, and `[[verifiers]]` plugins).
async fn list_verifiers(State(engine): State<Arc<OntologyEngine>>) -> impl IntoResponse {
    let verifiers = engine.list_verifiers();
    let default = verifiers.iter().find(|v| v.default).map(|v| v.name.clone());
    (
        StatusCode::OK,
        Json(json!({ "default": default, "verifiers": verifiers })),
    )
}

async fn metrics(State(engine): State<Arc<OntologyEngine>>) -> impl IntoResponse {
    let body = engine.metrics.render_prometheus();
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
}

fn parse_options(raw: &str) -> Result<ExtractionOptions> {
    ExtractionOptions::parse(raw).map_err(EngineError::BadRequest)
}

fn build_extraction_response(result: Bytes, format: OutputFormat) -> axum::response::Response {
    // Text formats answer with the text itself; `neo4j_csv` (several files) stays JSON,
    // and so does a text format asked for with `loss_report`: its envelope carries
    // `meta.loss_report`, which the bare text has no place for.
    // Only the envelope's fields are read; the rest is skipped without a `Value` tree.
    if format.is_text() {
        if let Some(v) = crate::serializer::json_bytes::Envelope::read(&result) {
            if v.has_loss_report() {
                tracing::info!(
                    format = format.as_str(),
                    "text format returned in its JSON envelope with meta.loss_report"
                );
            } else if let Some(content) = v.content.filter(|_| v.format.is_some()) {
                tracing::info!(
                    format = format.as_str(),
                    bytes = content.len(),
                    "text format returned raw"
                );
                let media = format!("{}; charset=utf-8", format.media_type());
                return (StatusCode::OK, [(header::CONTENT_TYPE, media)], content).into_response();
            }
        }
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json".to_string())],
        result,
    )
        .into_response()
}

async fn extract_sync(
    State(engine): State<Arc<OntologyEngine>>,
    mut multipart: Multipart,
) -> Result<axum::response::Response> {
    let max_bytes = engine.config.limits.sync_max_bytes;
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut filename = "upload".to_string();
    let mut content_type: Option<String> = None;
    let mut options = ExtractionOptions::for_request();

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| EngineError::BadRequest(format!("invalid multipart body: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "file" => {
                if let Some(fname) = field.file_name() {
                    if !fname.is_empty() {
                        filename = fname.to_string();
                    }
                }
                content_type = field.content_type().map(|s| s.to_string());

                let mut buf = Vec::new();
                while let Some(chunk) = field.chunk().await.map_err(|e| {
                    EngineError::BadRequest(format!("failed reading file field: {e}"))
                })? {
                    if buf.len() + chunk.len() > max_bytes {
                        return Err(EngineError::PayloadTooLarge(format!(
                            "uploaded file exceeds sync limit of {} bytes",
                            max_bytes
                        )));
                    }
                    buf.extend_from_slice(&chunk);
                }
                file_bytes = Some(buf);
            }
            "options" => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| EngineError::BadRequest(format!("failed reading options: {e}")))?;
                options = parse_options(&text)?;
            }
            _ => {}
        }
    }

    let bytes = file_bytes
        .ok_or_else(|| EngineError::BadRequest("multipart field 'file' is required".to_string()))?;

    let format = options.output_format;
    let result = engine
        .extract_sync_json_bytes(Bytes::from(bytes), filename, content_type, options)
        .await?;
    Ok(build_extraction_response(result, format))
}

async fn submit_job(
    State(engine): State<Arc<OntologyEngine>>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse> {
    if !engine.jobs.can_accept().await {
        engine
            .metrics
            .jobs_rejected
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Err(EngineError::TooManyRequests(format!(
            "async job queue capacity ({}) exceeded; retry later",
            engine.jobs.max_queued_jobs()
        )));
    }

    let max_bytes = engine.config.limits.async_max_bytes;
    let spool_id = Uuid::new_v4().to_string();
    let spool_path = engine.jobs.allocate_spool_path(&spool_id);

    let mut spooled = false;
    let mut filename = "upload".to_string();
    let mut content_type: Option<String> = None;
    let mut options = ExtractionOptions::for_request();

    let parse_res: Result<()> = async {
        while let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|e| EngineError::BadRequest(format!("invalid multipart body: {e}")))?
        {
            let name = field.name().unwrap_or_default().to_string();
            match name.as_str() {
                "file" => {
                    if let Some(fname) = field.file_name() {
                        if !fname.is_empty() {
                            filename = fname.to_string();
                        }
                    }
                    content_type = field.content_type().map(|s| s.to_string());

                    let mut file = tokio::fs::File::create(&spool_path).await.map_err(|e| {
                        EngineError::Internal(format!("failed creating spool file: {e}"))
                    })?;
                    let mut written = 0usize;
                    while let Some(chunk) = field.chunk().await.map_err(|e| {
                        EngineError::BadRequest(format!("failed streaming file chunk: {e}"))
                    })? {
                        written = written.saturating_add(chunk.len());
                        if written > max_bytes {
                            return Err(EngineError::PayloadTooLarge(format!(
                                "uploaded file exceeds async limit of {} bytes",
                                max_bytes
                            )));
                        }
                        file.write_all(&chunk).await.map_err(|e| {
                            EngineError::Internal(format!("failed writing spool chunk: {e}"))
                        })?;
                    }
                    file.flush().await.map_err(|e| {
                        EngineError::Internal(format!("failed flushing spool file: {e}"))
                    })?;
                    spooled = true;
                }
                "options" => {
                    let text = field.text().await.map_err(|e| {
                        EngineError::BadRequest(format!("failed reading options: {e}"))
                    })?;
                    options = parse_options(&text)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    if let Err(e) = parse_res {
        remove_spool_file(Some(spool_path));
        return Err(e);
    }

    if !spooled {
        remove_spool_file(Some(spool_path));
        return Err(EngineError::BadRequest(
            "multipart field 'file' is required".to_string(),
        ));
    }

    let status = engine
        .submit_spooled_job(spool_path, filename, content_type, options)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(status)))
}

async fn get_job_status(
    State(engine): State<Arc<OntologyEngine>>,
    Path(job_id): Path<String>,
) -> Result<impl IntoResponse> {
    let status = engine.jobs.get_status(&job_id).await?;
    Ok((StatusCode::OK, Json(status)))
}

async fn get_job_result(
    State(engine): State<Arc<OntologyEngine>>,
    Path(job_id): Path<String>,
) -> Result<axum::response::Response> {
    let (res, format) = engine.jobs.get_result_bytes(&job_id).await?;
    Ok(build_extraction_response(res, format))
}

async fn cancel_job(
    State(engine): State<Arc<OntologyEngine>>,
    Path(job_id): Path<String>,
) -> Result<impl IntoResponse> {
    let status = engine.jobs.cancel_job(&job_id).await?;
    Ok((StatusCode::OK, Json(status)))
}

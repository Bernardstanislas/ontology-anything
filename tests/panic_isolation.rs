//! A panic anywhere in an extraction must never take down a request, wedge a job or drop
//! a connection: sync calls answer `ENGINE_PANIC` (422) as typed JSON, async jobs end
//! `failed` with their spool file removed and their queue slot freed, and every caught
//! panic is counted in `ontology_panics_caught_total`.

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

use ontology_engine::api::http;
use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::error::{EngineError, Result};
use ontology_engine::ir::OntologyIR;
use ontology_engine::jobs::JobState;
use ontology_engine::pipeline::{ExtractionStrategy, PipelineContext};
use ontology_engine::preprocess::PreprocessedInput;
use ontology_engine::provider::mock::MockModelProvider;
use ontology_engine::schema::ExtractionOptions;

const SECRET: &str = "SECRET-CONTENT-42 김민수 is the CTO of Lumen Labs.";

/// A strategy with a bug: it panics on every input.
struct Panics;

#[async_trait]
impl ExtractionStrategy for Panics {
    fn name(&self) -> &str {
        "panics"
    }

    async fn extract(
        &self,
        _input: &PreprocessedInput,
        _options: &ExtractionOptions,
        _ctx: &PipelineContext,
    ) -> Result<OntologyIR> {
        panic!("test strategy bug");
    }

    async fn extract_ir_direct(
        &self,
        _input: &PreprocessedInput,
        _options: &ExtractionOptions,
        _ctx: &PipelineContext,
    ) -> Result<Option<OntologyIR>> {
        panic!("test strategy bug");
    }
}

fn engine() -> Arc<OntologyEngine> {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(MockModelProvider::new("mock")), true);
    engine.register_strategy(Arc::new(Panics));
    engine
}

fn panicking_options() -> ExtractionOptions {
    serde_json::from_value(json!({ "extraction_strategy": "panics" })).unwrap()
}

fn panics(engine: &OntologyEngine) -> u64 {
    engine.metrics.panics_caught.load(Ordering::Relaxed)
}

fn multipart(boundary: &str, filename: &str, data: &[u8], options: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"{filename}\"\r\nContent-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\n\
             Content-Type: application/json\r\n\r\n{options}\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    body
}

#[tokio::test]
async fn sync_extract_answers_a_typed_422_instead_of_unwinding() {
    let engine = engine();
    let err = engine
        .extract_sync(
            SECRET.as_bytes(),
            "note.txt".into(),
            Some("text/plain".into()),
            panicking_options(),
        )
        .await
        .expect_err("a panicking strategy must come back as an error");
    assert!(matches!(err, EngineError::EnginePanic(_)), "{err:?}");
    assert_eq!(err.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err.error_code(), "ENGINE_PANIC");
    let msg = err.to_string();
    assert!(msg.contains(".txt") && msg.contains("engine bug"), "{msg}");
    assert!(
        !msg.contains("SECRET") && !msg.contains("김민수") && !msg.contains("note"),
        "the error must not echo the file: {msg}"
    );
    assert_eq!(panics(&engine), 1);

    // The engine is still healthy: the next request runs normally.
    let ok = engine
        .extract_sync(
            SECRET.as_bytes(),
            "note.txt".into(),
            Some("text/plain".into()),
            ExtractionOptions::default(),
        )
        .await;
    assert!(ok.is_ok(), "engine must keep serving after a panic: {ok:?}");
}

#[tokio::test]
async fn http_extract_answers_json_422_and_metrics_count_it() {
    let engine = engine();
    let app = http::router(engine.clone());
    let boundary = "PANICBOUNDARY";
    let opts = json!({ "extraction_strategy": "panics" }).to_string();
    let req = Request::builder()
        .method("POST")
        .uri("/v1/ontology/extract")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart(
            boundary,
            "note.txt",
            SECRET.as_bytes(),
            &opts,
        )))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(v["error"]["code"], "ENGINE_PANIC");
    assert!(!String::from_utf8_lossy(&body).contains("SECRET"));

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let text = String::from_utf8(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        text.contains("ontology_panics_caught_total 1"),
        "panic counter missing from /metrics"
    );
}

#[tokio::test]
async fn http_panic_guard_answers_a_handler_panic_with_the_json_error_body() {
    let engine = engine();
    let app: Router = Router::new()
        .route(
            "/boom",
            get(|| async {
                panic!("handler bug");
                #[allow(unreachable_code)]
                ""
            }),
        )
        .layer(http::panic_guard(engine.metrics.clone()));
    let resp = app
        .oneshot(Request::builder().uri("/boom").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(v["error"]["code"], "ENGINE_PANIC");
    assert!(v["error"]["message"]
        .as_str()
        .unwrap()
        .contains("engine bug"));
    assert_eq!(panics(&engine), 1);
}

#[tokio::test]
async fn async_job_with_a_panic_ends_failed_and_frees_its_slot_and_spool() {
    let engine = engine();
    let spool = engine.jobs.allocate_spool_path("panic-job");
    std::fs::write(&spool, SECRET).unwrap();
    let status = engine
        .submit_spooled_job(
            spool.clone(),
            "note.txt".into(),
            Some("text/plain".into()),
            panicking_options(),
        )
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let last = loop {
        let s = engine.jobs.get_status(&status.job_id).await.unwrap();
        if s.status.is_terminal() || tokio::time::Instant::now() > deadline {
            break s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(last.status, JobState::Failed, "job stuck at {last:?}");
    let error = last.error.unwrap_or_default();
    assert!(error.contains("engine bug"), "{error}");
    assert!(!error.contains("SECRET"), "{error}");
    assert!(!spool.exists(), "spool file must be removed");
    assert_eq!(engine.jobs.active_jobs().await, 0);
    assert_eq!(engine.metrics.jobs_failed.load(Ordering::Relaxed), 1);
    assert_eq!(panics(&engine), 1);
    let res = engine.jobs.get_result_bytes(&status.job_id).await;
    assert!(matches!(res, Err(EngineError::UnprocessableEntity(_))));
}

#[tokio::test]
async fn failed_panic_job_is_reaped_by_the_ttl() {
    let mut cfg = EngineConfig::default();
    cfg.limits.job_ttl_secs = 1;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    engine.register_provider(Arc::new(MockModelProvider::new("mock")), true);
    engine.register_strategy(Arc::new(Panics));
    let spool = engine.jobs.allocate_spool_path("panic-ttl");
    std::fs::write(&spool, SECRET).unwrap();
    let status = engine
        .submit_spooled_job(spool, "note.txt".into(), None, panicking_options())
        .await
        .unwrap();
    for _ in 0..500 {
        if engine
            .jobs
            .get_status(&status.job_id)
            .await
            .unwrap()
            .status
            .is_terminal()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The TTL clock is wall time: one second, then the reaper removes the job.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(engine.jobs.cleanup_expired().await, 1);
    assert!(engine.jobs.get_status(&status.job_id).await.is_err());
}

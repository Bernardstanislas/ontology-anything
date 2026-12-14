//! Counterexample regression (OA-51): the `grounded_v3` symbolic fast path must not emit
//! garbled entity spans like "Clara quietly" or "Zephyr Dynamics last spring" as verified
//! facts. Out-of-template prose with adverbs / time phrases glued to a name must fall back
//! to the residual LLM path instead.

use async_trait::async_trait;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::error::Result;
use ontology_engine::ir::Modality;
use ontology_engine::pipeline::grounded_v3::symbolic::{extract_sentences, SentenceOutcome};
use ontology_engine::provider::{
    CompletionRequest, CompletionResponse, ModelProvider, ProviderCapabilities,
};
use ontology_engine::schema::{ExtractionOptions, OntologySchema, OutputFormat, SchemaMode};

struct CountingProvider {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ModelProvider for CountingProvider {
    fn name(&self) -> &str {
        "mock_adv_v3"
    }
    fn capabilities(&self, _model: Option<&str>) -> ProviderCapabilities {
        ProviderCapabilities {
            vision: true,
            audio: true,
            structured_output: true,
        }
    }
    fn default_model_for(&self, _modality: Modality) -> String {
        "mock/adv-v3".to_string()
    }
    async fn complete(&self, _req: CompletionRequest) -> Result<CompletionResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(CompletionResponse {
            truncated: false,
            content: "NONE".to_string(),
            model_used: "mock/adv-v3".to_string(),
            prompt_tokens: 10,
            completion_tokens: 1,
            cached_tokens: 0,
            reported_cost_usd: Some(0.0),
        })
    }
}

fn gold_schema() -> OntologySchema {
    serde_json::from_str(include_str!("../datasets/gold/schema.json")).expect("gold schema")
}

const GARBLED: &[&str] = &[
    "Clara quietly joined Zephyr Dynamics last spring.",
    "Clara quietly works for Zephyr Dynamics last spring.",
    "Zephyr Dynamics quietly hired Clara last spring.",
    "Zephyr Dynamics reportedly is based in Seoul since 2019.",
    // Partial match: WORKS_FOR is clean but the LEADS span "Project Nova, a Kepler Robotics project"
    // is not; the sentence must not be marked Covered with the LEADS fact silently dropped.
    "Elif Demir works for Kepler Robotics and leads Project Nova, a Kepler Robotics project.",
];

#[test]
fn adv_symbolic_rejects_adverb_and_time_phrase_spans() {
    let schema = gold_schema();
    for sent in GARBLED {
        let res = extract_sentences(&[(sent, 0)], &schema);
        let names: Vec<&str> = res.entities.iter().map(|e| e.name.as_str()).collect();
        for n in &names {
            assert!(
                n.split_whitespace()
                    .all(|t| t.chars().next().is_none_or(|c| !c.is_lowercase())),
                "garbled span {n:?} emitted for {sent:?}"
            );
        }
        assert_eq!(
            res.outcomes[0],
            SentenceOutcome::Residual,
            "{sent:?} must go to the LLM fallback, got {names:?}"
        );
    }
    // Clean template sentences stay on the deterministic path.
    let res = extract_sentences(
        &[
            ("Clara joined Zephyr Dynamics.", 0),
            ("Bram de Vries works for Lumen Labs.", 30),
        ],
        &schema,
    );
    assert_eq!(res.residual_sentences, 0);
    assert!(res
        .relations
        .iter()
        .any(|r| r.src_name == "Clara" && r.dst_name == "Zephyr Dynamics"));
    assert!(res
        .relations
        .iter()
        .any(|r| r.src_name == "Bram de Vries" && r.dst_name == "Lumen Labs"));
}

#[tokio::test]
async fn adv_symbolic_fast_path_emits_garbled_entity_spans() {
    let mut cfg = EngineConfig::default();
    cfg.cache.max_entries = 0;
    let engine = Arc::new(OntologyEngine::new(cfg).unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    engine.register_provider(
        Arc::new(CountingProvider {
            calls: calls.clone(),
        }),
        true,
    );

    for prefix in ["", "Lumen Labs is based in Seoul. "] {
        let before = calls.load(Ordering::SeqCst);
        let doc = format!("{prefix}Clara quietly joined Zephyr Dynamics last spring.");
        let opts = ExtractionOptions {
            source_tags: Default::default(),
            verifier: Default::default(),
            base_iri: None,
            schema_mode: SchemaMode::Strict,
            output_format: OutputFormat::PropertyGraph,
            extraction_strategy: "grounded_v3".to_string(),
            provider: None,
            ontology_schema: Some(gold_schema()),
            source_title: Some("adv_v3".to_string()),
            source_author: None,
            pin_models: false,
            known_entities: Vec::new(),
            schema_warnings: Vec::new(),
            check_direction: false,
            ..Default::default()
        };
        let out: Value = engine
            .extract_sync(
                doc.as_bytes(),
                "prose.txt".to_string(),
                Some("text/plain".to_string()),
                opts,
            )
            .await
            .unwrap();
        let names: Vec<String> = out["entities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["properties"]["name"].as_str().map(str::to_string))
            .collect();
        let garbled: Vec<&String> = names
            .iter()
            .filter(|n| *n == "Clara quietly" || *n == "Zephyr Dynamics last spring")
            .collect();
        let ai_calls = calls.load(Ordering::SeqCst) - before;
        assert!(
            garbled.is_empty(),
            "v3 deterministic path emitted wrong entities as verified facts with conf 1.0: {garbled:?} (ai_calls={ai_calls})"
        );
        assert!(
            ai_calls >= 1,
            "out-of-template prose must route to the LLM fallback (prefix={prefix:?})"
        );
        if !prefix.is_empty() {
            assert!(
                names.iter().any(|n| n == "Lumen Labs"),
                "clean sentence must still be extracted: {names:?}"
            );
        }
    }
}

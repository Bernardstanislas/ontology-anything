use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::error::{EngineError, Result};
use crate::ir::Modality;
use crate::provider::{CompletionRequest, CompletionResponse, ModelProvider, ProviderCapabilities};
use crate::schema::{ExtractionOptions, OntologySchema, OutputFormat, SchemaMode};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetManifest {
    pub dataset_name: String,
    pub version: String,
    pub description: String,
    pub samples: Vec<SampleItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SampleItem {
    pub id: String,
    pub file: String,
    pub modality: String,
    pub content_type: String,
    pub schema_file: Option<String>,
    pub schema_mode: SchemaMode,
    pub output_format: OutputFormat,
    pub source_title: Option<String>,
    pub source_author: Option<String>,
    pub description: String,
    pub expected_min_entities: usize,
    pub expected_min_relations: usize,
}

impl DatasetManifest {
    pub fn load(manifest_path: impl AsRef<Path>) -> Result<(Self, PathBuf)> {
        let path = manifest_path.as_ref();
        let raw = std::fs::read_to_string(path).map_err(|e| {
            EngineError::Config(format!(
                "failed to read dataset manifest '{}': {e}",
                path.display()
            ))
        })?;
        let manifest: Self = serde_json::from_str(&raw).map_err(|e| {
            EngineError::Config(format!(
                "invalid dataset manifest JSON '{}': {e}",
                path.display()
            ))
        })?;
        let base_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Ok((manifest, base_dir))
    }
}

impl SampleItem {
    pub fn file_path(&self, base_dir: &Path) -> PathBuf {
        base_dir.join(&self.file)
    }

    pub fn load_bytes(&self, base_dir: &Path) -> Result<Vec<u8>> {
        let p = self.file_path(base_dir);
        std::fs::read(&p).map_err(|e| {
            EngineError::Config(format!(
                "failed to read sample '{}' file '{}': {e}",
                self.id,
                p.display()
            ))
        })
    }

    pub fn load_schema(&self, base_dir: &Path) -> Result<Option<OntologySchema>> {
        match &self.schema_file {
            Some(rel) => {
                let p = base_dir.join(rel);
                let raw = std::fs::read_to_string(&p).map_err(|e| {
                    EngineError::Config(format!(
                        "failed to read schema '{}' for sample '{}': {e}",
                        p.display(),
                        self.id
                    ))
                })?;
                let yaml = crate::config::is_yaml_path(&p);
                tracing::debug!(path = %p.display(), sample = %self.id, yaml, "dataset schema read");
                let (what, parsed) = if yaml {
                    (
                        "YAML",
                        serde_yaml::from_str::<serde_json::Value>(&raw).map_err(|e| e.to_string()),
                    )
                } else {
                    (
                        "JSON",
                        serde_json::from_str::<serde_json::Value>(&raw).map_err(|e| e.to_string()),
                    )
                };
                // Rules next to properties (`minimum`, `pattern`, `enum`) become constraints.
                let schema: OntologySchema = parsed
                    .and_then(|mut v| {
                        crate::schema::desugar_inline_rules(&mut v, false)?;
                        serde_json::from_value(v).map_err(|e| e.to_string())
                    })
                    .map_err(|e| {
                        EngineError::InvalidSchema(format!(
                            "invalid schema {what} '{}': {e}",
                            p.display()
                        ))
                    })?;
                schema.validate()?;
                Ok(Some(schema))
            }
            None => Ok(None),
        }
    }

    pub fn build_options(&self, base_dir: &Path) -> Result<ExtractionOptions> {
        let ontology_schema = self.load_schema(base_dir)?;
        Ok(ExtractionOptions {
            source_tags: Default::default(),
            verifier: Default::default(),
            base_iri: None,
            schema_mode: self.schema_mode,
            output_format: self.output_format,
            extraction_strategy: "map_reduce_v1".to_string(),
            provider: None,
            ontology_schema,
            source_title: self.source_title.clone(),
            source_author: self.source_author.clone(),
            pin_models: false,
            known_entities: Vec::new(),
            schema_warnings: Vec::new(),
            check_direction: false,
            ..Default::default()
        })
    }
}

/// Deterministic, schema-aware mock provider for dataset E2E tests and offline benchmarks.
/// Supports optional simulated latency to benchmark concurrency backpressure and cache speedups.
pub struct DatasetBenchmarkProvider {
    name: String,
    model: String,
    simulated_latency: Duration,
    call_count: Arc<AtomicUsize>,
}

impl DatasetBenchmarkProvider {
    pub fn new(name: impl Into<String>, simulated_latency_ms: u64) -> Self {
        Self {
            name: name.into(),
            model: "benchmark/deterministic-v1".to_string(),
            simulated_latency: Duration::from_millis(simulated_latency_ms),
            call_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn call_count(&self) -> usize {
        self.call_count.load(Ordering::SeqCst)
    }

    pub fn call_counter(&self) -> Arc<AtomicUsize> {
        self.call_count.clone()
    }
}

#[async_trait]
impl ModelProvider for DatasetBenchmarkProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn capabilities(&self, _model: Option<&str>) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }

    fn default_model_for(&self, _modality: Modality) -> String {
        self.model.clone()
    }

    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        self.call_count.fetch_add(1, Ordering::SeqCst);

        if !self.simulated_latency.is_zero() {
            tokio::time::sleep(self.simulated_latency).await;
        }

        let model_used = request
            .model_override
            .clone()
            .unwrap_or_else(|| self.model.clone());

        let content = if request.system_prompt.contains("SCHEMA_INDUCTION") {
            json!({
                "entity_types": [
                    {
                        "name": "Person",
                        "description": "Engineer or team lead",
                        "properties": {
                            "name": { "type": "string", "required": true },
                            "role": { "type": "string", "required": false }
                        },
                        "keys": ["name"]
                    },
                    {
                        "name": "Project",
                        "description": "Engineering component or project",
                        "properties": {
                            "name": { "type": "string", "required": true },
                            "language": { "type": "string", "required": false }
                        },
                        "keys": ["name"]
                    }
                ],
                "relation_types": [
                    {
                        "name": "DESIGNS",
                        "source": "Person",
                        "target": "Project",
                        "description": "Person designs or leads Project"
                    }
                ]
            })
            .to_string()
        } else if request.system_prompt.contains("Incident")
            && request.system_prompt.contains("MITIGATED_BY")
        {
            // Multi-chunk incident postmortem responses with cross-chunk aliases to exercise Union-Find
            let is_first_chunk = request.user_prompt.contains("chunk #0");
            if is_first_chunk {
                json!({
                    "entities": [
                        {
                            "id": "inc1",
                            "type": "Incident",
                            "properties": { "name": "INC-2026-1201", "severity": "SEV1" },
                            "aliases": ["Ingestion Gateway Latency Spike"],
                            "evidence": "incident INC-2026-1201 (severity SEV1) caused elevated p99 latency"
                        },
                        {
                            "id": "svc1",
                            "type": "Service",
                            "properties": { "name": "Ingestion Gateway", "tier": "tier-0" },
                            "aliases": [],
                            "evidence": "Ingestion Gateway acts as the public HTTP and gRPC entry point"
                        },
                        {
                            "id": "svc2",
                            "type": "Service",
                            "properties": { "name": "Media Preprocessor", "tier": "tier-1" },
                            "aliases": [],
                            "evidence": "Ingestion Gateway depends on Media Preprocessor"
                        },
                        {
                            "id": "eng1",
                            "type": "Engineer",
                            "properties": { "name": "Han Jihoon", "role": "Incident Commander" },
                            "aliases": ["J. Han"],
                            "evidence": "On-call responder Han Jihoon (Incident Commander) mitigated the incident"
                        }
                    ],
                    "relations": [
                        {
                            "id": "r1",
                            "type": "AFFECTS",
                            "source_id": "inc1",
                            "target_id": "svc1",
                            "properties": {},
                            "evidence": "INC-2026-1201 caused intermittent HTTP 503 errors on Ingestion Gateway"
                        },
                        {
                            "id": "r2",
                            "type": "MITIGATED_BY",
                            "source_id": "inc1",
                            "target_id": "eng1",
                            "properties": {},
                            "evidence": "Han Jihoon mitigated the incident within 38 minutes"
                        },
                        {
                            "id": "r3",
                            "type": "DEPENDS_ON",
                            "source_id": "svc1",
                            "target_id": "svc2",
                            "properties": {},
                            "evidence": "Ingestion Gateway depends on Media Preprocessor"
                        }
                    ]
                })
                .to_string()
            } else {
                json!({
                    "entities": [
                        {
                            "id": "inc1",
                            "type": "Incident",
                            "properties": { "name": "INC-2026-1201", "severity": "SEV1" },
                            "aliases": [],
                            "evidence": "INC-2026-1201 officially resolved"
                        },
                        {
                            "id": "eng1",
                            "type": "Engineer",
                            "properties": { "name": "J. Han", "role": "Incident Commander" },
                            "aliases": ["Han Jihoon"],
                            "evidence": "Han Jihoon (also referenced as J. Han) coordinated directly"
                        },
                        {
                            "id": "eng2",
                            "type": "Engineer",
                            "properties": { "name": "Seo Jiwon", "role": "Storage SRE" },
                            "aliases": ["Jiwon Seo"],
                            "evidence": "Seo Jiwon triggered the orphan spool reaper"
                        },
                        {
                            "id": "svc3",
                            "type": "Service",
                            "properties": { "name": "Spool Storage", "tier": "tier-1" },
                            "aliases": [],
                            "evidence": "Media Preprocessor depends on Spool Storage"
                        }
                    ],
                    "relations": [
                        {
                            "id": "r1",
                            "type": "MITIGATED_BY",
                            "source_id": "inc1",
                            "target_id": "eng1",
                            "properties": {},
                            "evidence": "Han Jihoon deployed emergency rate limiting"
                        },
                        {
                            "id": "r2",
                            "type": "MITIGATED_BY",
                            "source_id": "inc1",
                            "target_id": "eng2",
                            "properties": {},
                            "evidence": "Seo Jiwon recovered 18 GB of temporary disk space"
                        }
                    ]
                })
                .to_string()
            }
        } else {
            let evidence = match request.modality {
                Modality::Text => "김철수 CTO가 Rust 기반 Ontology Engine을 설계합니다.",
                Modality::Image => {
                    "Diagram block: 김철수 designs Ontology Engine in Core Platform Team."
                }
                Modality::Audio => {
                    "Standup clip: 김철수 and 박민수 review Ontology Engine milestones."
                }
                Modality::Video => {
                    "Demo walkthrough: 김철수 presents Ontology Engine multimodal pipeline."
                }
            };
            let include_org = request.system_prompt.contains("Organization");
            if include_org {
                json!({
                    "entities": [
                        {
                            "id": "p1",
                            "type": "Person",
                            "properties": { "name": "김철수", "role": "CTO" },
                            "aliases": ["Chulsoo Kim"],
                            "evidence": evidence
                        },
                        {
                            "id": "pr1",
                            "type": "Project",
                            "properties": { "name": "Ontology Engine", "language": "Rust", "status": "active" },
                            "aliases": ["온톨로지 엔진"],
                            "evidence": evidence
                        },
                        {
                            "id": "org1",
                            "type": "Organization",
                            "properties": { "name": "Core Platform Team", "kind": "engineering" },
                            "aliases": [],
                            "evidence": evidence
                        }
                    ],
                    "relations": [
                        {
                            "id": "r1",
                            "type": "DESIGNS",
                            "source_id": "p1",
                            "target_id": "pr1",
                            "properties": {},
                            "evidence": evidence
                        },
                        {
                            "id": "r2",
                            "type": "WORKS_AT",
                            "source_id": "p1",
                            "target_id": "org1",
                            "properties": {},
                            "evidence": evidence
                        },
                        {
                            "id": "r3",
                            "type": "OWNED_BY",
                            "source_id": "pr1",
                            "target_id": "org1",
                            "properties": {},
                            "evidence": evidence
                        }
                    ],
                    "proposed_extensions": {
                        "entity_types": [
                            {
                                "name": "ExternalService",
                                "description": "External AI router",
                                "suggested_entities": [{ "name": "OpenRouter" }]
                            }
                        ],
                        "relation_types": [
                            {
                                "name": "USES_SERVICE",
                                "source": "Project",
                                "target": "ExternalService"
                            }
                        ]
                    }
                })
                .to_string()
            } else {
                json!({
                    "entities": [
                        {
                            "id": "p1",
                            "type": "Person",
                            "properties": { "name": "김철수", "role": "CTO" },
                            "aliases": ["Chulsoo Kim"],
                            "evidence": evidence
                        },
                        {
                            "id": "pr1",
                            "type": "Project",
                            "properties": { "name": "Ontology Engine", "language": "Rust" },
                            "aliases": ["온톨로지 엔진"],
                            "evidence": evidence
                        }
                    ],
                    "relations": [
                        {
                            "id": "r1",
                            "type": "DESIGNS",
                            "source_id": "p1",
                            "target_id": "pr1",
                            "properties": {},
                            "evidence": evidence
                        }
                    ]
                })
                .to_string()
            }
        };

        Ok(CompletionResponse {
            truncated: false,
            content,
            model_used,
            prompt_tokens: 180,
            completion_tokens: 110,
            cached_tokens: 0,
            reported_cost_usd: None,
        })
    }
}

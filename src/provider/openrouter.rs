use async_trait::async_trait;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::{debug, warn};

use crate::config::OpenRouterConfig;
use crate::error::{EngineError, Result};
use crate::ir::Modality;
use crate::provider::openai_wire::{self as wire, CallFailure, RetryPolicy};
use crate::provider::{
    CompletionRequest, CompletionResponse, DecisionRequest, DecisionResponse, ModelProvider,
    ProviderCapabilities, StructuredDecisionAnswer, StructuredDecisionRequest,
    StructuredDecisionResponse,
};
use std::collections::BTreeMap;

pub struct OpenRouterProvider {
    config: OpenRouterConfig,
    client: Client,
    /// Set after the gateway answers a Decisions API call with "not available" (HTTP 400,
    /// 401, 403, 404, 405 or 501), so later calls fail fast instead of retrying.
    decisions_unavailable: AtomicBool,
}

impl OpenRouterProvider {
    pub fn new(config: OpenRouterConfig) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs.max(1)))
            .build()
            .map_err(|e| EngineError::Config(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            config,
            client,
            decisions_unavailable: AtomicBool::new(false),
        })
    }

    fn candidate_models(&self, req: &CompletionRequest) -> Vec<String> {
        let primary = req
            .model_override
            .clone()
            .unwrap_or_else(|| self.default_model_for(req.modality));
        let mut models = vec![primary.clone()];
        for fb in &self.config.fallback_models {
            if fb != &primary && !models.contains(fb) {
                models.push(fb.clone());
            }
        }
        models
    }

    fn build_payload(&self, model: &str, req: &CompletionRequest) -> Value {
        let mut body = wire::chat_body(model, req);
        body["usage"] = json!({ "include": true });
        if let Some(ref schema) = req.json_schema {
            body["response_format"] = wire::json_schema_format(schema);
        }
        body
    }

    fn policy(&self) -> RetryPolicy {
        RetryPolicy::new(self.config.max_retries, self.config.base_backoff_ms)
    }

    fn api_key(&self) -> Result<String> {
        self.config.resolve_api_key().ok_or_else(|| {
            EngineError::Provider(format!(
                "OpenRouter API key not configured (set {} env var)",
                self.config.api_key_env
            ))
        })
    }

    async fn post(
        &self,
        url: &str,
        api_key: &str,
        payload: &Value,
    ) -> std::result::Result<(StatusCode, String), CallFailure> {
        wire::post_json(
            &self.client,
            url,
            Some(api_key),
            OPENROUTER_HEADERS,
            payload,
        )
        .await
    }

    async fn call_once(
        &self,
        model: &str,
        api_key: &str,
        req: &CompletionRequest,
    ) -> std::result::Result<CompletionResponse, CallFailure> {
        let url = wire::endpoint_url(&self.config.base_url, "chat/completions");
        let (status, text) = self
            .post(&url, api_key, &self.build_payload(model, req))
            .await?;
        wire::check_status(LABEL, status, &text, &format!("model '{model}'"))?;
        wire::parse_completion(&text, model, LABEL)
    }

    async fn decide_once(
        &self,
        api_key: &str,
        req: &DecisionRequest,
    ) -> std::result::Result<DecisionResponse, CallFailure> {
        let model = &req.model;
        let url = wire::endpoint_url(&self.config.base_url, "chat/completions");
        let mut payload = wire::decision_body(model, req, true);
        payload["usage"] = json!({ "include": true });
        let (status, text) = self.post(&url, api_key, &payload).await?;
        wire::check_status(LABEL, status, &text, &format!("decision model '{model}'"))?;
        wire::parse_decision(&text, model, LABEL)
    }

    fn decisions_url(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        if let Some(root) = base.strip_suffix("/api/v1") {
            format!("{root}/api/alpha/decisions")
        } else if let Some(root) = base.strip_suffix("/v1") {
            format!("{root}/alpha/decisions")
        } else {
            format!("{base}/decisions")
        }
    }

    async fn decide_structured_once(
        &self,
        api_key: &str,
        req: &StructuredDecisionRequest,
    ) -> std::result::Result<StructuredDecisionResponse, CallFailure> {
        let url = self.decisions_url();
        let model = &req.model;
        let payload = serde_json::to_value(req).map_err(|e| {
            CallFailure::Fatal(format!(
                "failed serializing structured decision request: {e}"
            ))
        })?;
        let (status, text) = self.post(&url, api_key, &payload).await?;
        let what = format!("structured decision model '{model}'");
        if matches!(status.as_u16(), 400 | 401 | 403 | 404 | 405 | 501) {
            return Err(CallFailure::Unavailable(format!(
                "{LABEL} HTTP {} for {what}: {}",
                status.as_u16(),
                wire::truncate(&text, 300)
            )));
        }
        wire::check_status(LABEL, status, &text, &what)?;

        let parsed: Value = serde_json::from_str(&text).map_err(|e| {
            CallFailure::Fatal(format!("invalid JSON from OpenRouter decisions: {e}"))
        })?;

        let answers_val = parsed.get("answers").ok_or_else(|| {
            CallFailure::Fatal("OpenRouter decisions response missing 'answers'".to_string())
        })?;
        let answers: BTreeMap<String, StructuredDecisionAnswer> =
            serde_json::from_value(answers_val.clone()).map_err(|e| {
                CallFailure::Fatal(format!(
                    "failed parsing OpenRouter decisions 'answers': {e}"
                ))
            })?;

        let prompt_tokens = parsed["usage"]["input_tokens"]
            .as_u64()
            .or_else(|| parsed["usage"]["prompt_tokens"].as_u64())
            .unwrap_or(0);
        let completion_tokens = parsed["usage"]["output_tokens"]
            .as_u64()
            .or_else(|| parsed["usage"]["completion_tokens"].as_u64())
            .unwrap_or(0);
        let cached_tokens = parsed["usage"]["cached_tokens"].as_u64().unwrap_or(0);
        let reported_cost_usd = parsed["usage"]["cost"].as_f64();
        let model_used = parsed["model"].as_str().unwrap_or(model).to_string();

        Ok(StructuredDecisionResponse {
            model_used,
            answers,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            reported_cost_usd,
        })
    }
}

const LABEL: &str = "OpenRouter";
/// OpenRouter's app attribution headers; other servers never get them.
const OPENROUTER_HEADERS: &[(&str, &str)] = &[
    ("HTTP-Referer", "https://ontology-anything.local"),
    ("X-Title", "ontology-engine"),
];

#[async_trait]
impl ModelProvider for OpenRouterProvider {
    fn name(&self) -> &str {
        "openrouter"
    }

    fn capabilities(&self, model: Option<&str>) -> ProviderCapabilities {
        let m = model.unwrap_or(&self.config.text_model).to_lowercase();
        let audio = m.contains("gemini") || m.contains("gpt-4o-audio") || m.contains("audio");
        let vision = !m.contains("text-only");
        ProviderCapabilities {
            vision,
            audio,
            structured_output: true,
        }
    }

    fn decision_model(&self) -> Option<String> {
        (self.config.decisions_enabled
            && !self.config.decision_model.trim().is_empty()
            && !self.decisions_unavailable.load(Ordering::Relaxed))
        .then(|| self.config.decision_model.clone())
    }

    fn max_output_tokens(&self) -> u32 {
        self.config.max_output_tokens.max(256)
    }

    fn default_model_for(&self, modality: Modality) -> String {
        match modality {
            Modality::Text => self.config.text_model.clone(),
            Modality::Image | Modality::Video => self.config.vision_model.clone(),
            Modality::Audio => self.config.audio_model.clone(),
        }
    }

    fn endpoint(&self) -> Option<String> {
        Some(self.config.base_url.trim_end_matches('/').to_string())
    }

    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        let api_key = self.api_key()?;
        let models = self.candidate_models(&request);
        wire::complete_with_fallback(LABEL, &models, self.policy(), |model| {
            let (api_key, request) = (&api_key, &request);
            async move { self.call_once(&model, api_key, request).await }
        })
        .await
    }

    async fn decide(&self, request: DecisionRequest) -> Result<DecisionResponse> {
        let api_key = self.api_key()?;
        match wire::retry_call(LABEL, &request.model, self.policy(), || {
            self.decide_once(&api_key, &request)
        })
        .await
        {
            Ok(resp) => Ok(resp),
            Err(f @ (CallFailure::Fatal(_) | CallFailure::Unavailable(_))) => {
                Err(EngineError::Provider(f.message()))
            }
            Err(f) => Err(EngineError::Provider(format!(
                "OpenRouter decision model '{}' failed: {}",
                request.model,
                f.message()
            ))),
        }
    }

    async fn decide_structured(
        &self,
        request: StructuredDecisionRequest,
    ) -> Result<StructuredDecisionResponse> {
        if !self.config.decisions_enabled || self.decisions_unavailable.load(Ordering::Relaxed) {
            return Err(EngineError::Provider(format!(
                "Decisions API is not available for '{}'; continuing without it",
                request.model
            )));
        }
        let api_key = self.api_key()?;
        debug!(model = %request.model, questions = request.questions.len(), "calling OpenRouter Decisions API");
        match wire::retry_call(LABEL, &request.model, self.policy(), || {
            self.decide_structured_once(&api_key, &request)
        })
        .await
        {
            Ok(resp) => Ok(resp),
            Err(CallFailure::Unavailable(msg)) => {
                self.decisions_unavailable.store(true, Ordering::Relaxed);
                warn!(model = %request.model, error = %msg, "Decisions API unavailable; later calls skip it and extraction continues LLM-only");
                Err(EngineError::Provider(msg))
            }
            Err(CallFailure::Fatal(msg)) => Err(EngineError::Provider(msg)),
            Err(f) => Err(EngineError::Provider(format!(
                "OpenRouter structured decision model '{}' failed: {}",
                request.model,
                f.message()
            ))),
        }
    }
}

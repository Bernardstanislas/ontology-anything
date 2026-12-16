//! The OpenAI chat-completions wire format shared by every HTTP provider: request
//! bodies, response parsing, status classification and the retry loop. OpenRouter adds
//! its own fields on top; an OpenAI-compatible server (Ollama, vLLM, LM Studio) gets
//! the plain body.

use base64::Engine as _;
use rand::Rng;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::future::Future;
use std::time::Duration;
use tracing::{debug, warn};

use crate::provider::{
    CompletionRequest, CompletionResponse, DecisionRequest, DecisionResponse, TokenLogprob,
    TopTokenLogprob,
};

/// How one HTTP call ended when it did not succeed.
pub(crate) enum CallFailure {
    /// The endpoint is not offered for this account, key or model.
    Unavailable(String),
    Retryable(String),
    InFlightBudget(String),
    Fatal(String),
}

impl CallFailure {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Unavailable(m)
            | Self::Retryable(m)
            | Self::InFlightBudget(m)
            | Self::Fatal(m) => m,
        }
    }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max).collect::<String>())
    }
}

/// `{base}/{path}` without a doubled slash.
pub(crate) fn endpoint_url(base: &str, path: &str) -> String {
    format!("{}/{path}", base.trim_end_matches('/'))
}

/// The user message: the prompt, then every image and the audio clip.
fn user_content(req: &CompletionRequest) -> Vec<Value> {
    let mut content: Vec<Value> = vec![json!({ "type": "text", "text": req.user_prompt })];
    for img in &req.images {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&img.bytes);
        content.push(json!({
            "type": "image_url",
            "image_url": { "url": format!("data:{};base64,{}", img.mime_type, b64) }
        }));
    }
    if let Some(ref audio) = req.audio {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&audio.bytes);
        let format = match audio.mime_type.as_str() {
            "audio/mpeg" => "mp3",
            "audio/flac" => "flac",
            "audio/mp4" => "m4a",
            _ => "wav",
        };
        content.push(json!({
            "type": "input_audio",
            "input_audio": { "data": b64, "format": format }
        }));
    }
    content
}

/// A plain chat-completions body: model, temperature, output limit and messages.
pub(crate) fn chat_body(model: &str, req: &CompletionRequest) -> Value {
    json!({
        "model": model,
        "temperature": req.temperature.unwrap_or(0.0),
        "max_tokens": req.max_tokens.unwrap_or(crate::provider::LEGACY_MAX_TOKENS),
        "messages": [
            { "role": "system", "content": req.system_prompt },
            { "role": "user", "content": user_content(req) }
        ]
    })
}

/// A plain decision body; token logprobs are asked for when `logprobs` is set.
pub(crate) fn decision_body(model: &str, req: &DecisionRequest, logprobs: bool) -> Value {
    let mut body = json!({
        "model": model,
        "temperature": req.temperature.unwrap_or(0.0),
        "max_tokens": req.max_tokens,
        "messages": [
            { "role": "system", "content": req.system_prompt },
            { "role": "user", "content": req.user_prompt }
        ]
    });
    if logprobs && req.logprobs {
        body["logprobs"] = json!(true);
        if let Some(top_k) = req.top_logprobs {
            body["top_logprobs"] = json!(top_k);
        }
    }
    body
}

/// `response_format` asking for JSON that follows `schema`.
pub(crate) fn json_schema_format(schema: &Value) -> Value {
    json!({
        "type": "json_schema",
        "json_schema": { "name": "ontology_extraction", "strict": false, "schema": schema }
    })
}

/// POSTs `payload` and returns the status and body text. `api_key` is sent as a bearer
/// token only when present; it is never logged.
pub(crate) async fn post_json(
    client: &Client,
    url: &str,
    api_key: Option<&str>,
    headers: &[(&str, &str)],
    payload: &Value,
) -> Result<(StatusCode, String), CallFailure> {
    let mut rb = client.post(url).json(payload);
    if let Some(key) = api_key {
        rb = rb.bearer_auth(key);
    }
    for (k, v) in headers {
        rb = rb.header(*k, *v);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| CallFailure::Retryable(format!("network/timeout error: {e}")))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| CallFailure::Retryable(format!("failed reading response body: {e}")))?;
    Ok((status, text))
}

/// Sorts a non-success status into retryable, budget-wait or fatal. `what` names the
/// call in the message, e.g. `model 'x'` or `decision model 'x'`.
pub(crate) fn check_status(
    label: &str,
    status: StatusCode,
    text: &str,
    what: &str,
) -> Result<(), CallFailure> {
    if status == StatusCode::PAYMENT_REQUIRED && text.contains("in_flight_budget_exhausted") {
        return Err(CallFailure::InFlightBudget(format!(
            "{label} HTTP 402 in_flight_budget_exhausted for {what}"
        )));
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(CallFailure::Retryable(format!(
            "{label} HTTP {} for {what}",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        return Err(CallFailure::Fatal(format!(
            "{label} HTTP {} for {what}: {}",
            status.as_u16(),
            truncate(text, 300)
        )));
    }
    Ok(())
}

fn message_content(parsed: &Value, label: &str, kind: &str) -> Result<String, CallFailure> {
    let message = &parsed["choices"][0]["message"];
    if !message.is_object() {
        return Err(CallFailure::Fatal(format!(
            "{label} {kind}response missing choices[0].message"
        )));
    }
    match &message["content"] {
        Value::String(s) => Ok(s.clone()),
        Value::Null => Ok(String::new()),
        _ => Err(CallFailure::Fatal(format!(
            "{label} {kind}response missing choices[0].message.content"
        ))),
    }
}

struct Usage {
    prompt: u64,
    completion: u64,
    cached: u64,
    cost: Option<f64>,
}

fn usage(parsed: &Value) -> Usage {
    let u = &parsed["usage"];
    Usage {
        prompt: u["prompt_tokens"].as_u64().unwrap_or(0),
        completion: u["completion_tokens"].as_u64().unwrap_or(0),
        cached: u["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
        cost: u["cost"].as_f64(),
    }
}

fn parse_json(text: &str, label: &str) -> Result<Value, CallFailure> {
    serde_json::from_str(text)
        .map_err(|e| CallFailure::Fatal(format!("invalid JSON from {label}: {e}")))
}

/// Reads a chat-completions reply.
pub(crate) fn parse_completion(
    text: &str,
    model: &str,
    label: &str,
) -> Result<CompletionResponse, CallFailure> {
    let parsed = parse_json(text, label)?;
    let content = message_content(&parsed, label, "")?;
    let u = usage(&parsed);
    let model_used = parsed["model"].as_str().unwrap_or(model).to_string();
    let finish = parsed["choices"][0]["finish_reason"]
        .as_str()
        .or_else(|| parsed["choices"][0]["native_finish_reason"].as_str())
        .unwrap_or("");
    let truncated = matches!(
        finish.to_ascii_lowercase().as_str(),
        "length" | "max_tokens"
    );
    if truncated {
        warn!(model = %model_used, completion_tokens = u.completion, "reply stopped at the output token limit");
    }
    Ok(CompletionResponse {
        content,
        model_used,
        prompt_tokens: u.prompt,
        completion_tokens: u.completion,
        cached_tokens: u.cached,
        reported_cost_usd: u.cost,
        truncated,
    })
}

/// Reads a decision reply with its token logprobs, when the server sent them.
pub(crate) fn parse_decision(
    text: &str,
    model: &str,
    label: &str,
) -> Result<DecisionResponse, CallFailure> {
    let parsed = parse_json(text, label)?;
    let content = message_content(&parsed, label, "decision ")?;
    let mut token_logprobs = Vec::new();
    if let Some(arr) = parsed["choices"][0]["logprobs"]["content"].as_array() {
        for item in arr {
            let Some(tok) = item["token"].as_str() else {
                continue;
            };
            let top = item["top_logprobs"]
                .as_array()
                .map(|tops| {
                    tops.iter()
                        .filter_map(|t| {
                            Some(TopTokenLogprob {
                                token: t["token"].as_str()?.to_string(),
                                logprob: t["logprob"].as_f64()?,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            token_logprobs.push(TokenLogprob {
                token: tok.to_string(),
                logprob: item["logprob"].as_f64().unwrap_or(0.0),
                top_logprobs: top,
            });
        }
    }
    let u = usage(&parsed);
    Ok(DecisionResponse {
        content,
        model_used: parsed["model"].as_str().unwrap_or(model).to_string(),
        token_logprobs,
        prompt_tokens: u.prompt,
        completion_tokens: u.completion,
        cached_tokens: u.cached,
        reported_cost_usd: u.cost,
    })
}

/// Retry settings of one provider.
#[derive(Clone, Copy)]
pub(crate) struct RetryPolicy {
    pub max_retries: usize,
    pub base_ms: u64,
}

impl RetryPolicy {
    pub(crate) fn new(max_retries: usize, base_backoff_ms: u64) -> Self {
        Self {
            max_retries: max_retries.max(1),
            base_ms: base_backoff_ms.max(10),
        }
    }
}

/// Runs `call` until it succeeds, retrying rate limits, server errors and network errors
/// with jittered exponential backoff, and waiting out a busy in-flight budget (at most 8
/// times). A fatal or unavailable answer ends at once. The last failure is returned.
pub(crate) async fn retry_call<T, F, Fut>(
    label: &str,
    model: &str,
    policy: RetryPolicy,
    mut call: F,
) -> Result<T, CallFailure>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, CallFailure>>,
{
    let mut attempt = 0usize;
    let mut budget_waits = 0u32;
    loop {
        debug!(provider = label, model = %model, attempt = attempt + 1, "calling model");
        match call().await {
            Ok(v) => return Ok(v),
            Err(CallFailure::InFlightBudget(msg)) => {
                budget_waits += 1;
                warn!(provider = label, model = %model, wait = budget_waits, error = %msg, "in-flight budget busy; waiting before retry");
                if budget_waits >= 8 {
                    return Err(CallFailure::InFlightBudget(msg));
                }
                let wait_ms = (1500u64 * budget_waits as u64).min(10_000);
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            Err(CallFailure::Retryable(msg)) => {
                attempt += 1;
                warn!(provider = label, model = %model, attempt, error = %msg, "retryable model error");
                if attempt >= policy.max_retries {
                    return Err(CallFailure::Retryable(msg));
                }
                let exp = policy.base_ms.saturating_mul(1u64 << (attempt - 1).min(6));
                let jitter = rand::thread_rng().gen_range(0..=(policy.base_ms / 2).max(1));
                tokio::time::sleep(Duration::from_millis(exp + jitter)).await;
            }
            Err(other) => return Err(other),
        }
    }
}

/// Tries `models` in order through [`retry_call`]; a model that fails falls through to
/// the next one, except a budget that never freed up, which ends the chain.
pub(crate) async fn complete_with_fallback<F, Fut>(
    label: &str,
    models: &[String],
    policy: RetryPolicy,
    mut call: F,
) -> crate::error::Result<CompletionResponse>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<CompletionResponse, CallFailure>>,
{
    let mut errors: Vec<String> = Vec::new();
    for (i, model) in models.iter().enumerate() {
        match retry_call(label, model, policy, || call(model.clone())).await {
            Ok(resp) => return Ok(resp),
            Err(CallFailure::InFlightBudget(msg)) => {
                return Err(crate::error::EngineError::Provider(msg))
            }
            Err(fail) => {
                let msg = fail.message();
                warn!(provider = label, model = %model, error = %msg, "model failed");
                errors.push(msg);
            }
        }
        if let Some(next) = models.get(i + 1) {
            warn!(provider = label, failed_model = %model, next_model = %next, "falling back to next model");
        }
    }
    Err(crate::error::EngineError::Provider(format!(
        "all {label} models failed: {}",
        errors.join(" | ")
    )))
}

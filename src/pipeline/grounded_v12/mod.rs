//! `grounded_v12`: Stage-3 adversarial evidence adjudication & precision-first relation
//! gleaning, qualified structured-header resolution, exact Korean clause-boundary parsing,
//! and strict zero-UFR grounding hygiene.
//!
//! Key algorithmic improvements over `grounded_v11`:
//! 1. **Stage-3 Adversarial Evidence Adjudication & Precision-First Gleaning (`adjudicate`).**
//!    Replaces v7-v11's recall-only world-knowledge Pass-3 gleaner with a single unified
//!    adversarial evidence verification pass (`-R`, `-E`, `+R`, `OK`) over the document's
//!    numbered sentences, grounded entities, and candidate relations:
//!    - Prunes unsupported, speculative, incidental co-occurrence, and inverted relations
//!      (`-R`) while keeping all directly evidenced relations.
//!    - Conservatively prunes clear non-entities (`-E`: works, TV shows, journals, awards,
//!      generic English descriptive phrases) without touching real named institutions.
//!    - Recovers missed directly-evidenced relations (`+R`: coalitions/mergers `SUBSIDIARY_OF`,
//!      explicit containment, nationality, biographical coreference), gated by Rust schema,
//!      discourse-component, and 3-sentence locality verification (`UFR = 0.0000%`).
//! 2. **Qualified structured-header resolution (`v12_structured_headers`).** Deterministically
//!    maps `<qualifier> <entity_alias>` table headers (e.g. `office city`, `hq city`) to
//!    schema entity columns and links them at zero LLM cost.
//! 3. **Exact Korean clause-boundary parsing (`v12_symbolic_fixes`).** Prevents greedy
//!    cross-comma object capture in Korean symbolic templates.
//! 4. **Inherited media tie-breaking & zero-UFR grounding gate.** Retains v11's transcript-only
//!    3rd-hearing audio tie-breaker, multilingual verbatim boundary-alias recovery, and strict
//!    3-sentence grounding gate.

pub mod adjudicate;

use async_trait::async_trait;
use std::collections::HashMap;
use std::time::Instant;
use tracing::{info, warn};

use crate::bench::prices::PriceTable;
use crate::error::{EngineError, Result};
use crate::ir::{Modality, OntologyIR};
use crate::pipeline::grounded_v11::{review as review_v11, GroundedV11Config, GroundedV11Strategy};
use crate::pipeline::grounded_v2::{DocStats, Route};
use crate::pipeline::grounded_v5::{borrow_full_text, DEFAULT_PROSE_MODEL};
use crate::pipeline::grounded_v7::glean;
use crate::pipeline::{ExtractionStrategy, PipelineContext};
use crate::preprocess::PreprocessedInput;
use crate::provider::CompletionRequest;
use crate::schema::ExtractionOptions;

pub const NAME: &str = "grounded_v12";

/// Default prose adjudication model for `grounded_v12`.
pub const DEFAULT_ADJUDICATE_MODEL_V12: &str = DEFAULT_PROSE_MODEL;

#[derive(Debug, Clone)]
pub struct GroundedV12Config {
    /// Inherited pipeline configuration with v12 adjudication, symbolic, and structured upgrades.
    pub v11: GroundedV11Config,
    /// Enable Stage-3 adversarial evidence adjudication & precision-first relation gleaning.
    pub enable_adjudicate: bool,
    /// Longest document (in characters) that runs Stage-3 adjudication.
    pub adjudicate_max_chars: usize,
    /// Maximum entities listed in the Stage-3 adjudication prompt.
    pub adjudicate_max_entities: usize,
}

impl Default for GroundedV12Config {
    fn default() -> Self {
        let mut v11 = GroundedV11Config::default();
        // Qualified structured-header resolution & Korean clause-boundary symbolic fixes.
        v11.v10.v9.v8.v7.v6.v5.v12_symbolic_fixes = true;
        v11.v10.v9.v8.v7.v6.v5.v12_structured_headers = true;
        let max_chars = v11.v10.v9.v8.v7.glean_max_chars;
        Self {
            v11,
            enable_adjudicate: true,
            adjudicate_max_chars: max_chars,
            adjudicate_max_entities: 60,
        }
    }
}

pub struct GroundedV12Strategy {
    cfg: GroundedV12Config,
    v11: GroundedV11Strategy,
    prices: PriceTable,
}

impl Default for GroundedV12Strategy {
    fn default() -> Self {
        Self::new(GroundedV12Config::default())
    }
}

impl GroundedV12Strategy {
    pub fn new(cfg: GroundedV12Config) -> Self {
        Self {
            v11: GroundedV11Strategy::new(cfg.v11.clone()),
            prices: PriceTable::frozen(),
            cfg,
        }
    }

    pub fn take_stats(&self) -> Vec<DocStats> {
        self.v11.take_stats()
    }

    pub fn config(&self) -> &GroundedV12Config {
        &self.cfg
    }

    fn adjudicate_model(&self, options: &ExtractionOptions) -> String {
        options
            .provider
            .as_ref()
            .and_then(|p| p.model.clone())
            .or_else(|| self.cfg.v11.v10.v9.v8.v7.v6.v5.critic_model.clone())
            .or_else(|| self.cfg.v11.v10.v9.v8.v7.v6.v5.prose_model.clone())
            .unwrap_or_else(|| DEFAULT_ADJUDICATE_MODEL_V12.to_string())
    }

    async fn run_adjudicate(
        &self,
        ir: &mut OntologyIR,
        text: &str,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<()> {
        let t0 = Instant::now();
        let schema = ir.schema.clone();
        let (raw, norm) = glean::sentences(text);
        if raw.is_empty() {
            return Ok(());
        }
        let mut order: Vec<(usize, usize)> = ir
            .entities
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                glean::mention_sentences(&norm, e)
                    .first()
                    .map(|&first| (first, i))
            })
            .collect();
        order.sort_unstable();
        order.truncate(self.cfg.adjudicate_max_entities);
        let ent_order: Vec<usize> = order.into_iter().map(|(_, i)| i).collect();
        if ent_order.len() < 2 {
            return Ok(());
        }
        let pos: HashMap<&str, usize> = ent_order
            .iter()
            .enumerate()
            .map(|(k, &i)| (ir.entities[i].id.as_str(), k))
            .collect();
        let listed_ents: Vec<(String, String, Vec<String>)> = ent_order
            .iter()
            .map(|&i| {
                let e = &ir.entities[i];
                (
                    e.entity_type.clone(),
                    glean::entity_name(e),
                    e.aliases.clone(),
                )
            })
            .collect();
        let mut rel_order: Vec<usize> = Vec::new();
        let mut listed_rels: Vec<(String, usize, usize)> = Vec::new();
        for (ri, r) in ir.relations.iter().enumerate() {
            if let (Some(&si), Some(&ti)) =
                (pos.get(r.source_id.as_str()), pos.get(r.target_id.as_str()))
            {
                rel_order.push(ri);
                listed_rels.push((r.relation_type.clone(), si, ti));
            }
        }
        let model = self.adjudicate_model(options);
        let req = CompletionRequest {
            max_tokens: None,
            modality: Modality::Text,
            system_prompt: format!(
                "[{}]\n{}",
                adjudicate::PROMPT_VERSION_ADJUDICATE_V12,
                adjudicate::system_prompt(&schema)
            ),
            user_prompt: adjudicate::user_prompt(&raw, &listed_ents, &listed_rels),
            images: vec![],
            audio: None,
            json_schema: None,
            model_override: Some(model),
            temperature: Some(0.0),
        };
        let resp = {
            let _permit = ctx
                .ai_semaphore
                .acquire()
                .await
                .map_err(|_| EngineError::Internal("AI semaphore closed".to_string()))?;
            ctx.provider.complete(req).await
        };
        let r = match resp {
            Ok(r) => r,
            Err(e) => {
                ctx.metrics.record_ai_call(0, 0, false);
                warn!(
                    strategy = NAME,
                    file = %ctx.filename,
                    error = %e,
                    "grounded_v12 adjudicate call failed; keeping v11 graph"
                );
                return Ok(());
            }
        };
        ctx.metrics
            .record_ai_call(r.prompt_tokens, r.completion_tokens, true);
        let cost = self
            .prices
            .cost(
                &r.model_used,
                r.prompt_tokens,
                r.cached_tokens,
                r.completion_tokens,
            )
            .or(r.reported_cost_usd)
            .unwrap_or(0.0);
        ctx.metrics.record_route(Route::Small.as_str());
        ctx.metrics.record_cost(cost);
        let m = &mut ir.meta;
        m.ai_calls = Some(m.ai_calls.unwrap_or(0) + 1);
        m.tokens_in = Some(m.tokens_in.unwrap_or(0) + r.prompt_tokens);
        m.tokens_out = Some(m.tokens_out.unwrap_or(0) + r.completion_tokens);
        m.cost_usd = Some(m.cost_usd.unwrap_or(0.0) + cost);

        let parsed = adjudicate::parse(&r.content);
        let rep = adjudicate::apply(ir, &schema, &norm, &raw, &ent_order, &rel_order, &parsed);
        // Re-apply strict zero-UFR grounding & demonym-WITHIN hygiene gate.
        let _ = review_v11::apply(ir, text, &norm);
        info!(
            strategy = NAME,
            file = %ctx.filename,
            model = %r.model_used,
            tokens_in = r.prompt_tokens,
            tokens_out = r.completion_tokens,
            cost_usd = cost,
            removed_entities = rep.removed_entities,
            removed_relations = rep.removed_relations,
            added_relations = rep.added_relations,
            elapsed_ms = t0.elapsed().as_millis() as u64,
            "grounded_v12 stage-3 adjudication"
        );
        Ok(())
    }
}

/// Renames the strategy in JSON written straight from an earlier version's arena.
fn rename_strategy(bytes: Vec<u8>) -> Vec<u8> {
    const FROM: &[u8] = b"\"extraction_strategy\":\"grounded_v11\"";
    const TO: &[u8] = b"\"extraction_strategy\":\"grounded_v12\"";
    match bytes.windows(FROM.len()).position(|w| w == FROM) {
        Some(pos) => {
            let mut out = Vec::with_capacity(bytes.len());
            out.extend_from_slice(&bytes[..pos]);
            out.extend_from_slice(TO);
            out.extend_from_slice(&bytes[pos + FROM.len()..]);
            out
        }
        None => bytes,
    }
}

#[async_trait]
impl ExtractionStrategy for GroundedV12Strategy {
    fn name(&self) -> &str {
        NAME
    }

    async fn extract_json_direct(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<Option<Vec<u8>>> {
        Ok(self
            .v11
            .extract_json_direct(input, options, ctx)
            .await?
            .map(rename_strategy))
    }

    async fn extract_ir_direct(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<Option<OntologyIR>> {
        Ok(self
            .v11
            .extract_ir_direct(input, options, ctx)
            .await?
            .map(|mut ir| {
                ir.meta.extraction_strategy = NAME.to_string();
                ir
            }))
    }

    async fn extract(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<OntologyIR> {
        let mut ir = self.v11.extract(input, options, ctx).await?;
        ir.meta.extraction_strategy = NAME.to_string();
        if input.modality == Modality::Text && self.cfg.enable_adjudicate {
            let text = borrow_full_text(input);
            let model_path = ir.meta.ai_calls.unwrap_or(0) > 0;
            if model_path
                && !ir.schema.relation_types.is_empty()
                && ir.entities.len() >= 2
                && text.chars().count() <= self.cfg.adjudicate_max_chars
            {
                self.run_adjudicate(&mut ir, &text, options, ctx).await?;
            }
        }
        Ok(ir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configures_v12_without_mutating_v11_defaults() {
        let c = GroundedV12Config::default();
        assert!(c.enable_adjudicate);
        assert!(c.v11.v10.v9.v8.v7.v6.v5.v12_symbolic_fixes);
        assert!(c.v11.v10.v9.v8.v7.v6.v5.v12_structured_headers);
        assert!(c.v11.v10.v9.v8.v7.enable_glean);

        let v11 = GroundedV11Config::default();
        assert!(!v11.v10.v9.v8.v7.v6.v5.v12_symbolic_fixes);
        assert!(!v11.v10.v9.v8.v7.v6.v5.v12_structured_headers);
        assert!(v11.v10.v9.v8.v7.enable_glean);
    }

    #[test]
    fn renames_arena_json() {
        let b = br#"{"meta":{"extraction_strategy":"grounded_v11","x":1}}"#.to_vec();
        assert_eq!(
            rename_strategy(b),
            br#"{"meta":{"extraction_strategy":"grounded_v12","x":1}}"#.to_vec()
        );
    }
}

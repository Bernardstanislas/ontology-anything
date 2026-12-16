//! `grounded_v7`: `grounded_v6` plus a second hearing for media, document-level relation
//! gleaning and Korean mention-boundary aliases.
//!
//! Everything v6 does still runs first and unchanged in kind; v7 aims at the places v6
//! loses:
//!
//! 1. **Second hearing (audio, video).** v3-v6 hold any name the two speech hearings
//!    spell differently. v7 keeps a non-Person name when the second hearing is a few edits
//!    away (`ClaimDesk` / `claim task`); a person's name still needs the same spelling
//!    twice. For video, the dedicated audio model's sentences also link entities that are
//!    already verified (`Project Nova uses Grid Track.`), so slide-only fragments no
//!    longer lose their relations.
//! 2. **Relation gleaning (`glean`).** One more model call per short prose document
//!    lists the relations the first passes missed (a place's state or country, an
//!    organization's country, a nationality). Rust keeps an answer only when its types fit
//!    the schema and both entities are mentioned at most two sentences apart.
//! 3. **Korean boundaries (`boundary`).** Titles, honorifics and stacked place prefixes
//!    become aliases copied from the text (`김` + `김 선수`, `연방 하원` + `미국 연방 하원`).
//!    Zero model calls.

pub mod boundary;
pub mod glean;

use async_trait::async_trait;
use std::time::Instant;
use tracing::{info, warn};

use crate::bench::prices::PriceTable;
use crate::error::{EngineError, Result};
use crate::ir::{Modality, OntologyIR};
use crate::pipeline::grounded_v2::{DocStats, Route};
use crate::pipeline::grounded_v5::{borrow_full_text, DEFAULT_PROSE_MODEL};
use crate::pipeline::grounded_v6::{GroundedV6Config, GroundedV6Strategy};
use crate::pipeline::{ExtractionStrategy, PipelineContext};
use crate::preprocess::PreprocessedInput;
use crate::provider::CompletionRequest;
use crate::schema::ExtractionOptions;

pub const NAME: &str = "grounded_v7";

#[derive(Debug, Clone)]
pub struct GroundedV7Config {
    /// Everything v7 inherits from v6 (and through it, v5).
    pub v6: GroundedV6Config,
    /// Run the relation-gleaning call on short prose documents.
    pub enable_glean: bool,
    /// Longest document (in characters) that gets a gleaning call: one v5 batch.
    pub glean_max_chars: usize,
    /// Most entities listed in a gleaning prompt.
    pub glean_max_entities: usize,
    /// Add Korean title / stacked-name aliases.
    pub enable_boundary_aliases: bool,
    /// Widest sentence gap for a gleaned relation with a Person endpoint. v7 allows
    /// [`glean::MAX_SENTENCE_GAP`]; `grounded_v8` asks for the same sentence (0).
    pub glean_person_gap: usize,
    /// Widest sentence gap for a gleaned relation with no Person endpoint. v7-v9 allow
    /// [`glean::MAX_SENTENCE_GAP`].
    pub glean_other_gap: usize,
    /// Require cross-sentence gleaned relations to share a bridge entity between the two
    /// sentences (discourse continuity). Off for v7-v9; `grounded_v10` turns it on.
    pub glean_require_bridge: bool,
    /// Extend discourse-component connectivity to `WITHIN` cross-sentence gleaned relations
    /// as well. Off for v7-v10; `grounded_v11` turns it on.
    pub glean_bridge_all: bool,
}

impl Default for GroundedV7Config {
    fn default() -> Self {
        let mut v6 = GroundedV6Config::default();
        v6.v5.asr_near_match = true;
        v6.v5.second_hearing_relations = true;
        Self {
            glean_max_chars: v6.v5.batch_chars,
            v6,
            enable_glean: true,
            glean_max_entities: 60,
            enable_boundary_aliases: true,
            glean_person_gap: glean::MAX_SENTENCE_GAP,
            glean_other_gap: glean::MAX_SENTENCE_GAP,
            glean_require_bridge: false,
            glean_bridge_all: false,
        }
    }
}

pub struct GroundedV7Strategy {
    cfg: GroundedV7Config,
    v6: GroundedV6Strategy,
    prices: PriceTable,
}

impl Default for GroundedV7Strategy {
    fn default() -> Self {
        Self::new(GroundedV7Config::default())
    }
}

impl GroundedV7Strategy {
    pub fn new(cfg: GroundedV7Config) -> Self {
        Self {
            v6: GroundedV6Strategy::new(cfg.v6.clone()),
            prices: PriceTable::frozen(),
            cfg,
        }
    }

    pub fn take_stats(&self) -> Vec<DocStats> {
        self.v6.take_stats()
    }

    pub fn config(&self) -> &GroundedV7Config {
        &self.cfg
    }

    fn glean_model(&self, options: &ExtractionOptions) -> String {
        options
            .provider
            .as_ref()
            .and_then(|p| p.model.clone())
            .or_else(|| self.cfg.v6.v5.critic_model.clone())
            .or_else(|| self.cfg.v6.v5.prose_model.clone())
            .unwrap_or_else(|| DEFAULT_PROSE_MODEL.to_string())
    }

    /// One gleaning call; adds the verified relations to `ir`. A failed call keeps `ir`.
    async fn glean(
        &self,
        ir: &mut OntologyIR,
        text: &str,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<()> {
        let t0 = Instant::now();
        let schema = ir.schema.clone();
        let (raw, norm) = glean::sentences(text);
        if raw.len() < 2 {
            return Ok(());
        }
        // Entities that the text mentions, in order of first mention.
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
        order.truncate(self.cfg.glean_max_entities);
        let order: Vec<usize> = order.into_iter().map(|(_, i)| i).collect();
        if order.len() < 2 {
            return Ok(());
        }
        let pos: std::collections::HashMap<&str, usize> = order
            .iter()
            .enumerate()
            .map(|(k, &i)| (ir.entities[i].id.as_str(), k))
            .collect();
        let listed: Vec<(String, String, Vec<String>)> = order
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
        let rels: Vec<(String, usize, usize)> = ir
            .relations
            .iter()
            .filter_map(|r| {
                Some((
                    r.relation_type.clone(),
                    *pos.get(r.source_id.as_str())?,
                    *pos.get(r.target_id.as_str())?,
                ))
            })
            .collect();
        let model = self.glean_model(options);
        let req = CompletionRequest {
            max_tokens: None,
            modality: Modality::Text,
            system_prompt: format!(
                "[{}]\n{}",
                glean::PROMPT_VERSION_V7,
                glean::system_prompt(&schema)
            ),
            user_prompt: glean::user_prompt(&raw, &listed, &rels),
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
                warn!(strategy = NAME, file = %ctx.filename, error = %e, "grounded_v7 glean call failed; keeping v6 relations");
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
        let proposals = glean::parse(&r.content);
        let report = glean::apply_with_bridge_all(
            ir,
            &schema,
            &norm,
            &raw,
            &order,
            &proposals,
            self.cfg.glean_person_gap,
            self.cfg.glean_other_gap,
            self.cfg.glean_require_bridge,
            self.cfg.glean_bridge_all,
        );
        info!(
            strategy = NAME,
            file = %ctx.filename,
            model = %r.model_used,
            tokens_in = r.prompt_tokens,
            tokens_out = r.completion_tokens,
            cost_usd = cost,
            proposed = report.proposed,
            added = report.added,
            rejected_schema = report.rejected_schema,
            rejected_locality = report.rejected_locality,
            duplicates = report.duplicates,
            elapsed_ms = t0.elapsed().as_millis() as u64,
            "grounded_v7 relation gleaning"
        );
        Ok(())
    }
}

/// Renames the strategy in JSON written straight from an earlier version's arena.
fn rename_strategy(bytes: Vec<u8>) -> Vec<u8> {
    const TO: &[u8] = b"\"extraction_strategy\":\"grounded_v7\"";
    for from in [
        &b"\"extraction_strategy\":\"grounded_v6\""[..],
        &b"\"extraction_strategy\":\"grounded_v5\""[..],
        &b"\"extraction_strategy\":\"grounded_v3\""[..],
    ] {
        if let Some(pos) = bytes.windows(from.len()).position(|w| w == from) {
            let mut out = Vec::with_capacity(bytes.len());
            out.extend_from_slice(&bytes[..pos]);
            out.extend_from_slice(TO);
            out.extend_from_slice(&bytes[pos + from.len()..]);
            return out;
        }
    }
    bytes
}

#[async_trait]
impl ExtractionStrategy for GroundedV7Strategy {
    fn name(&self) -> &str {
        NAME
    }

    /// Facts Rust proved on its own (tables, symbolic sentences) are written straight from
    /// the arena, as in v5 and v6: no model answer to complete there.
    async fn extract_json_direct(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<Option<Vec<u8>>> {
        Ok(self
            .v6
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
            .v6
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
        let mut ir = self.v6.extract(input, options, ctx).await?;
        ir.meta.extraction_strategy = NAME.to_string();
        if input.modality != Modality::Text {
            return Ok(ir);
        }
        let text = borrow_full_text(input);
        if self.cfg.enable_boundary_aliases {
            let r = boundary::apply(&mut ir, &text);
            info!(
                strategy = NAME,
                file = %ctx.filename,
                stripped = r.stripped,
                titled = r.titled,
                stacked = r.stacked,
                "grounded_v7 boundary aliases"
            );
        }
        let model_path = ir.meta.ai_calls.unwrap_or(0) > 0;
        if self.cfg.enable_glean
            && model_path
            && !ir.schema.relation_types.is_empty()
            && ir.entities.len() >= 2
            && text.chars().count() <= self.cfg.glean_max_chars
        {
            self.glean(&mut ir, &text, options, ctx).await?;
        }
        Ok(ir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_arena_json() {
        for from in ["grounded_v6", "grounded_v5", "grounded_v3"] {
            let b = format!(r#"{{"meta":{{"extraction_strategy":"{from}","x":1}}}}"#);
            assert_eq!(
                rename_strategy(b.into_bytes()),
                br#"{"meta":{"extraction_strategy":"grounded_v7","x":1}}"#.to_vec()
            );
        }
    }

    #[test]
    fn turns_on_the_second_hearing() {
        let c = GroundedV7Config::default();
        assert!(c.v6.v5.asr_near_match && c.v6.v5.second_hearing_relations);
        assert!(c.v6.v5.source_ordered_headers && c.v6.enable_hygiene);
        assert!(!GroundedV6Config::default().v5.asr_near_match);
    }
}

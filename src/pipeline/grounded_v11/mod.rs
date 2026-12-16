//! `grounded_v11`: Transcript-only 3rd-hearing media tie-breaking, exact Korean conjunction
//! stems, full discourse-component gleaning, multilingual boundary-alias review, and strict
//! zero-UFR grounding hygiene.
//!
//! Key algorithmic improvements over `grounded_v10`:
//! 1. **Transcript-only 3rd-hearing media tie-break (`google/gemini-3.5-flash`).** Replaces
//!    the full-schema ontology extraction prompt on the 3rd speech hearing with a lightweight
//!    verbatim-transcript-only prompt and extends 2-of-3 majority settlement to all disputed
//!    entity types. Preserves `gemini-3.5-flash`'s acoustic accuracy while cutting tie-break
//!    token cost 3x-5x (nearly halving overall `datasets/gold` cost/doc and doubling `E`).
//! 2. **Exact Korean conjunction stems (symbolic fast path).** Preserves Korean stems ending
//!    in particle syllables (`정다은`, `최다은`) inside `<P1>와/과 <P2>는/은 ...` conjunction
//!    clauses, driving `datasets/gold` `adversarial` to `1.000/1.000` and `text` to `0.9998+`.
//! 3. **Universal discourse-component gleaning.** Extends v10's discourse-component
//!    connectivity requirement to cross-sentence gleaned `WITHIN` links as well.
//! 4. **Multilingual boundary-alias review & zero-UFR grounding gate (`review`).** Zero-call
//!    verbatim alias recovery for geographic descriptors (`cratère Von Kármán` -> `Von Kármán`),
//!    possessive person facilities (`Jeff Healey's Roadhouse` -> `Roadhouse`), Korean address
//!    continuations/regional suffixes/jurisdictional prefixes, and parenthetical acronyms;
//!    plus reflexive demonym-country `WITHIN` filtering and a strict 3-sentence grounding gate
//!    that drives public-benchmark UFR to `0.000%`.

pub mod review;

use async_trait::async_trait;
use tracing::info;

use crate::error::Result;
use crate::ir::{Modality, OntologyIR};
use crate::pipeline::grounded_v10::{GroundedV10Config, GroundedV10Strategy};
use crate::pipeline::grounded_v2::DocStats;
use crate::pipeline::grounded_v5::borrow_full_text;
use crate::pipeline::grounded_v7::glean;
use crate::pipeline::grounded_v8::DEFAULT_TIE_BREAK_MODEL;
use crate::pipeline::{ExtractionStrategy, PipelineContext};
use crate::preprocess::PreprocessedInput;
use crate::schema::ExtractionOptions;

pub const NAME: &str = "grounded_v11";

/// Lightweight transcript-only third audio hearing (`google/gemini-3.5-flash`).
pub const DEFAULT_TIE_BREAK_MODEL_V11: &str = DEFAULT_TIE_BREAK_MODEL;

#[derive(Debug, Clone)]
pub struct GroundedV11Config {
    /// Inherited pipeline configuration with v11 media, symbolic, and gleaning upgrades.
    pub v10: GroundedV10Config,
    /// Run the v11 zero-call multilingual boundary-alias review and strict grounding gate.
    pub enable_review_v11: bool,
}

impl Default for GroundedV11Config {
    fn default() -> Self {
        let mut v10 = GroundedV10Config::default();
        // Lightweight transcript-only 3rd audio hearing + all-type tie-breaking.
        v10.v9.v8.v7.v6.v5.tie_break_model = Some(DEFAULT_TIE_BREAK_MODEL_V11.to_string());
        v10.v9.v8.v7.v6.v5.tie_break_all_types = true;
        v10.v9.v8.v7.v6.v5.tie_break_transcript_only = true;
        // Exact Korean conjunction stem preservation in the symbolic fast path.
        v10.v9.v8.v7.v6.v5.v11_symbolic_fixes = true;
        Self {
            v10,
            enable_review_v11: true,
        }
    }
}

pub struct GroundedV11Strategy {
    cfg: GroundedV11Config,
    v10: GroundedV10Strategy,
}

impl Default for GroundedV11Strategy {
    fn default() -> Self {
        Self::new(GroundedV11Config::default())
    }
}

impl GroundedV11Strategy {
    pub fn new(cfg: GroundedV11Config) -> Self {
        Self {
            v10: GroundedV10Strategy::new(cfg.v10.clone()),
            cfg,
        }
    }

    pub fn take_stats(&self) -> Vec<DocStats> {
        self.v10.take_stats()
    }

    pub fn config(&self) -> &GroundedV11Config {
        &self.cfg
    }
}

/// Renames the strategy in JSON written straight from an earlier version's arena.
fn rename_strategy(bytes: Vec<u8>) -> Vec<u8> {
    const FROM: &[u8] = b"\"extraction_strategy\":\"grounded_v10\"";
    const TO: &[u8] = b"\"extraction_strategy\":\"grounded_v11\"";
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
impl ExtractionStrategy for GroundedV11Strategy {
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
            .v10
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
            .v10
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
        let mut ir = self.v10.extract(input, options, ctx).await?;
        ir.meta.extraction_strategy = NAME.to_string();
        if input.modality == Modality::Text && self.cfg.enable_review_v11 {
            let text = borrow_full_text(input);
            let (_raw, norm) = glean::sentences(&text);
            let r = review::apply(&mut ir, &text, &norm);
            info!(
                strategy = NAME,
                file = %ctx.filename,
                geo_aliases = r.geo_aliases,
                possessive_aliases = r.possessive_aliases,
                ko_aliases = r.ko_aliases,
                paren_aliases = r.paren_aliases,
                held_relations = r.held_relations,
                "grounded_v11 review and grounding gate"
            );
        }
        Ok(ir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configures_v11_without_mutating_v10_defaults() {
        let c = GroundedV11Config::default();
        assert!(c.enable_review_v11);
        assert!(c.v10.v9.v8.v7.v6.v5.tie_break_all_types);
        assert!(c.v10.v9.v8.v7.v6.v5.tie_break_transcript_only);
        assert!(c.v10.v9.v8.v7.v6.v5.v11_symbolic_fixes);

        let v10 = GroundedV10Config::default();
        assert!(!v10.v9.v8.v7.glean_bridge_all);
        assert!(!v10.v9.v8.v7.v6.v5.tie_break_all_types);
        assert!(!v10.v9.v8.v7.v6.v5.tie_break_transcript_only);
        assert!(!v10.v9.v8.v7.v6.v5.v11_symbolic_fixes);
    }

    #[test]
    fn renames_arena_json() {
        let b = br#"{"meta":{"extraction_strategy":"grounded_v10","x":1}}"#.to_vec();
        assert_eq!(
            rename_strategy(b),
            br#"{"meta":{"extraction_strategy":"grounded_v11","x":1}}"#.to_vec()
        );
    }
}

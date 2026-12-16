//! `grounded_v10`: `grounded_v9` plus exact Korean stem preservation in the symbolic
//! fast path, same-sentence gleaning locality, and general mention review.
//!
//! Zero extra model calls; reuses all v8/v9 prompts and cassettes.
//!
//! 1. **Exact Korean stems (symbolic fast path).** Avoids double-stripping particles from
//!    nouns whose topic/role suffix was already split (`정다은`, `프로젝트 노을`,
//!    `신민서 분석가` -> `신민서`).
//! 2. **Same-sentence gleaning.** Non-Person gleaned relations (`LOCATED_IN`, `WITHIN`,
//!    `SUBSIDIARY_OF`) now require both endpoints in the same sentence, matching v8's rule
//!    for Person relations and cutting cross-sentence false-positive bursts.
//! 3. **General mention review (`review`).** Holds pronoun-only entities of any type (not
//!    only `Person`), adds bare-name aliases for Person names carrying a leading title
//!    (`Engineer Ingrid Holm` -> `Ingrid Holm`), and adds verbatim stacked place/org
//!    prefix aliases across all scripts (`U.S. Air Force Institute of Technology`,
//!    `수원 팔달산`).

pub mod review;

use async_trait::async_trait;
use tracing::info;

use crate::error::Result;
use crate::ir::{Modality, OntologyIR};
use crate::pipeline::grounded_v2::DocStats;
use crate::pipeline::grounded_v5::borrow_full_text;
use crate::pipeline::grounded_v9::{GroundedV9Config, GroundedV9Strategy};
use crate::pipeline::{ExtractionStrategy, PipelineContext};
use crate::preprocess::PreprocessedInput;
use crate::schema::ExtractionOptions;

pub const NAME: &str = "grounded_v10";

#[derive(Debug, Clone)]
pub struct GroundedV10Config {
    /// Everything v10 inherits from v9 (and through it, v8, v7, v6 and v5).
    pub v9: GroundedV9Config,
    /// Run the v10 zero-call mention review (pronouns of any type, leading title aliases,
    /// general stacked place/org aliases).
    pub enable_review: bool,
}

impl Default for GroundedV10Config {
    fn default() -> Self {
        let mut v9 = GroundedV9Config::default();
        v9.v8.v7.glean_require_bridge = true;
        v9.v8.v7.v6.v5.fix_ko_particle_strip = true;
        Self {
            v9,
            enable_review: true,
        }
    }
}

pub struct GroundedV10Strategy {
    cfg: GroundedV10Config,
    v9: GroundedV9Strategy,
}

impl Default for GroundedV10Strategy {
    fn default() -> Self {
        Self::new(GroundedV10Config::default())
    }
}

impl GroundedV10Strategy {
    pub fn new(cfg: GroundedV10Config) -> Self {
        Self {
            v9: GroundedV9Strategy::new(cfg.v9.clone()),
            cfg,
        }
    }

    pub fn take_stats(&self) -> Vec<DocStats> {
        self.v9.take_stats()
    }

    pub fn config(&self) -> &GroundedV10Config {
        &self.cfg
    }
}

/// Renames the strategy in JSON written straight from an earlier version's arena.
fn rename_strategy(bytes: Vec<u8>) -> Vec<u8> {
    const FROM: &[u8] = b"\"extraction_strategy\":\"grounded_v9\"";
    const TO: &[u8] = b"\"extraction_strategy\":\"grounded_v10\"";
    match bytes.windows(FROM.len()).position(|w| w == FROM) {
        Some(pos) => {
            let mut out = Vec::with_capacity(bytes.len() + 1);
            out.extend_from_slice(&bytes[..pos]);
            out.extend_from_slice(TO);
            out.extend_from_slice(&bytes[pos + FROM.len()..]);
            out
        }
        None => bytes,
    }
}

#[async_trait]
impl ExtractionStrategy for GroundedV10Strategy {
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
            .v9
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
            .v9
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
        let mut ir = self.v9.extract(input, options, ctx).await?;
        ir.meta.extraction_strategy = NAME.to_string();
        if input.modality == Modality::Text && self.cfg.enable_review {
            let text = borrow_full_text(input);
            let r = review::apply(&mut ir, &text);
            info!(
                strategy = NAME,
                file = %ctx.filename,
                pronouns_held = r.pronouns_held,
                held_relations = r.held_relations,
                leading_titles = r.leading_titles,
                stacked = r.stacked,
                "grounded_v10 mention review"
            );
        }
        Ok(ir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_on_v10_levers_and_keeps_v9_defaults_untouched() {
        let c = GroundedV10Config::default();
        assert!(c.enable_review);
        assert!(c.v9.v8.v7.glean_require_bridge);
        assert!(c.v9.v8.v7.v6.v5.fix_ko_particle_strip);
        let v9 = GroundedV9Config::default();
        assert!(!v9.v8.v7.glean_require_bridge);
        assert!(!v9.v8.v7.v6.v5.fix_ko_particle_strip);
    }

    #[test]
    fn renames_arena_json() {
        let b = br#"{"meta":{"extraction_strategy":"grounded_v9","x":1}}"#.to_vec();
        assert_eq!(
            rename_strategy(b),
            br#"{"meta":{"extraction_strategy":"grounded_v10","x":1}}"#.to_vec()
        );
    }
}

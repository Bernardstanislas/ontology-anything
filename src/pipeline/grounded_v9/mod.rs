//! `grounded_v9`: `grounded_v8` plus a nested-mention review.
//!
//! Everything v8 does still runs; v9 then checks every entity it is about to publish
//! against the source text (`prune`). A name the text only writes inside a longer
//! extracted name (`Canada` in `Liberal Party of Canada`, `인천` in `인천국제공항`) is
//! part of that name, not a mention of its own: the entity is held, with the relations
//! that need it. Zero model calls, the same prompts as v8.

pub mod prune;

use async_trait::async_trait;
use tracing::info;

use crate::error::Result;
use crate::ir::{Modality, OntologyIR};
use crate::pipeline::grounded_v2::DocStats;
use crate::pipeline::grounded_v5::borrow_full_text;
use crate::pipeline::grounded_v8::{GroundedV8Config, GroundedV8Strategy};
use crate::pipeline::{ExtractionStrategy, PipelineContext};
use crate::preprocess::PreprocessedInput;
use crate::schema::ExtractionOptions;

pub const NAME: &str = "grounded_v9";

#[derive(Debug, Clone)]
pub struct GroundedV9Config {
    /// Everything v9 inherits from v8 (and through it, v7, v6 and v5).
    pub v8: GroundedV8Config,
    /// Hold entities the text only names inside a longer extracted name.
    pub enable_prune: bool,
}

impl Default for GroundedV9Config {
    fn default() -> Self {
        Self {
            v8: GroundedV8Config::default(),
            enable_prune: true,
        }
    }
}

pub struct GroundedV9Strategy {
    cfg: GroundedV9Config,
    v8: GroundedV8Strategy,
}

impl Default for GroundedV9Strategy {
    fn default() -> Self {
        Self::new(GroundedV9Config::default())
    }
}

impl GroundedV9Strategy {
    pub fn new(cfg: GroundedV9Config) -> Self {
        Self {
            v8: GroundedV8Strategy::new(cfg.v8.clone()),
            cfg,
        }
    }

    pub fn take_stats(&self) -> Vec<DocStats> {
        self.v8.take_stats()
    }

    pub fn config(&self) -> &GroundedV9Config {
        &self.cfg
    }
}

/// Renames the strategy in JSON written straight from an earlier version's arena.
fn rename_strategy(bytes: Vec<u8>) -> Vec<u8> {
    const FROM: &[u8] = b"\"extraction_strategy\":\"grounded_v8\"";
    const TO: &[u8] = b"\"extraction_strategy\":\"grounded_v9\"";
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
impl ExtractionStrategy for GroundedV9Strategy {
    fn name(&self) -> &str {
        NAME
    }

    /// Facts Rust proved on its own (tables, symbolic sentences) are written straight from
    /// the arena, as in v5-v8.
    async fn extract_json_direct(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<Option<Vec<u8>>> {
        Ok(self
            .v8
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
            .v8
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
        let mut ir = self.v8.extract(input, options, ctx).await?;
        ir.meta.extraction_strategy = NAME.to_string();
        if input.modality == Modality::Text && self.cfg.enable_prune {
            let text = borrow_full_text(input);
            let r = prune::apply(&mut ir, &text);
            info!(
                strategy = NAME,
                file = %ctx.filename,
                nested = r.nested,
                held_relations = r.relations,
                "grounded_v9 nested mentions"
            );
        }
        Ok(ir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_on_the_v9_lever_and_keeps_v8() {
        let c = GroundedV9Config::default();
        assert!(c.enable_prune);
        assert_eq!(
            c.v8.v7.v6.v5.tie_break_model,
            GroundedV8Config::default().v7.v6.v5.tie_break_model
        );
    }

    #[test]
    fn renames_arena_json() {
        let b = br#"{"meta":{"extraction_strategy":"grounded_v8","x":1}}"#.to_vec();
        assert_eq!(
            rename_strategy(b),
            br#"{"meta":{"extraction_strategy":"grounded_v9","x":1}}"#.to_vec()
        );
    }
}

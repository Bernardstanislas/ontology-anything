//! `grounded_v6`: `grounded_v5` plus source-ordered structured rows and a deterministic
//! graph-hygiene pass.
//!
//! v6 sends exactly the same model requests as v5, so it costs the same and replays the
//! same cassettes. What changes is what Rust does with the answers:
//!
//! 1. **Source-ordered JSONL columns.** `serde_json` sorts object keys, so v3-v5 saw
//!    `lead, organization, project, tool` and linked every row through `organization`.
//!    v6 keeps the author's column order, so ties for the row's hub go to the first
//!    column (`project`), as they already do for CSV, JSON and YAML.
//! 2. **Graph hygiene (`hygiene`).** After v5's verifier and closure:
//!    * anonymized initials keep only the initial (`A 씨` -> `A`, `K기자` -> `K`);
//!    * a Person named only by a pronoun (`He`) goes to `held` with its relations;
//!    * same-type entities that name the same thing merge: a leading article
//!      (`the United States`), dotted or bare initialisms (`U.S.`, `USA` -> `United
//!      States (of America)`) and exact repeats, keeping every surface form as an alias;
//!    * relations are re-pointed to the merged entity, self-loops go to `held`, and
//!      repeated relations collapse into one with the union of their provenance.

pub mod hygiene;

use async_trait::async_trait;
use std::time::Instant;
use tracing::info;

use crate::error::Result;
use crate::ir::OntologyIR;
use crate::pipeline::grounded_v2::DocStats;
use crate::pipeline::grounded_v5::{GroundedV5Config, GroundedV5Strategy};
use crate::pipeline::{ExtractionStrategy, PipelineContext};
use crate::preprocess::PreprocessedInput;
use crate::schema::ExtractionOptions;

pub const NAME: &str = "grounded_v6";

#[derive(Debug, Clone)]
pub struct GroundedV6Config {
    /// Everything v6 inherits from v5 (models, thresholds, passes, closure).
    pub v5: GroundedV5Config,
    /// Run the graph-hygiene pass on model-assisted results.
    pub enable_hygiene: bool,
}

impl Default for GroundedV6Config {
    fn default() -> Self {
        Self {
            v5: GroundedV5Config {
                source_ordered_headers: true,
                ..GroundedV5Config::default()
            },
            enable_hygiene: true,
        }
    }
}

pub struct GroundedV6Strategy {
    cfg: GroundedV6Config,
    v5: GroundedV5Strategy,
}

impl Default for GroundedV6Strategy {
    fn default() -> Self {
        Self::new(GroundedV6Config::default())
    }
}

impl GroundedV6Strategy {
    pub fn new(cfg: GroundedV6Config) -> Self {
        Self {
            v5: GroundedV5Strategy::new(cfg.v5.clone()),
            cfg,
        }
    }

    pub fn take_stats(&self) -> Vec<DocStats> {
        self.v5.take_stats()
    }

    pub fn config(&self) -> &GroundedV6Config {
        &self.cfg
    }
}

/// Renames the strategy in JSON written straight from v5's (or v3's) arena.
fn rename_strategy(bytes: Vec<u8>) -> Vec<u8> {
    const TO: &[u8] = b"\"extraction_strategy\":\"grounded_v6\"";
    for from in [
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
impl ExtractionStrategy for GroundedV6Strategy {
    fn name(&self) -> &str {
        NAME
    }

    /// Facts Rust proved on its own (tables, symbolic sentences, media fast path) are
    /// written straight from the arena, as in v5: they need no hygiene.
    async fn extract_json_direct(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<Option<Vec<u8>>> {
        Ok(self
            .v5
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
            .v5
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
        let mut ir = self.v5.extract(input, options, ctx).await?;
        ir.meta.extraction_strategy = NAME.to_string();
        if self.cfg.enable_hygiene {
            let t0 = Instant::now();
            let report = hygiene::apply(&mut ir);
            info!(
                strategy = NAME,
                file = %ctx.filename,
                renamed = report.renamed,
                merged = report.merged,
                pronouns_held = report.pronouns_held,
                self_loops_held = report.self_loops_held,
                duplicate_relations = report.duplicate_relations,
                elapsed_us = t0.elapsed().as_micros() as u64,
                "grounded_v6 hygiene pass"
            );
        }
        Ok(ir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_arena_json() {
        let v5 = br#"{"meta":{"extraction_strategy":"grounded_v5","x":1}}"#.to_vec();
        assert_eq!(
            rename_strategy(v5),
            br#"{"meta":{"extraction_strategy":"grounded_v6","x":1}}"#.to_vec()
        );
        let v3 = br#"{"meta":{"extraction_strategy":"grounded_v3"}}"#.to_vec();
        assert_eq!(
            rename_strategy(v3),
            br#"{"meta":{"extraction_strategy":"grounded_v6"}}"#.to_vec()
        );
    }
}

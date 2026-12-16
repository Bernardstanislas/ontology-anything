//! `grounded_v8`: `grounded_v7` with a third hearing for disputed names, tighter relation
//! gleaning and more Korean mention boundaries.
//!
//! Everything v7 does still runs; v8 changes three places where v7 loses facts or adds
//! wrong ones:
//!
//! 1. **Third hearing (audio, video).** v3-v7 hold a person's name when the two speech
//!    hearings spell it differently (`Sarah Cant` / `Sarah Kent`). v8 asks one more audio
//!    model to transcribe the clip and keeps the spelling that two of the three hearings
//!    agree on. With no majority the name stays held, so a misheard name is never
//!    published.
//! 2. **Tighter gleaning.** A gleaned relation with a Person endpoint (born in, works for,
//!    studied at) now needs both names in the same sentence; place and organization links
//!    keep v7's two-sentence window.
//! 3. **Korean boundaries (`boundary`).** A possessive person phrase gives the person it
//!    names (`박씨의 딸` -> `박`), and a `전`/`현` (former/current) before a title is not
//!    part of the name (`전 전 청장` -> `전`). Zero model calls.

pub mod boundary;

use async_trait::async_trait;
use tracing::info;

use crate::error::Result;
use crate::ir::{Modality, OntologyIR};
use crate::pipeline::grounded_v2::DocStats;
use crate::pipeline::grounded_v5::borrow_full_text;
use crate::pipeline::grounded_v7::{GroundedV7Config, GroundedV7Strategy};
use crate::pipeline::{ExtractionStrategy, PipelineContext};
use crate::preprocess::PreprocessedInput;
use crate::schema::ExtractionOptions;

pub const NAME: &str = "grounded_v8";

/// The third listener for disputed speech names: a different, newer model than both
/// earlier hearings (`gemini-2.5-flash-lite`, `gemini-3-flash-preview`).
pub const DEFAULT_TIE_BREAK_MODEL: &str = "google/gemini-3.5-flash";

#[derive(Debug, Clone)]
pub struct GroundedV8Config {
    /// Everything v8 inherits from v7 (and through it, v6 and v5).
    pub v7: GroundedV7Config,
    /// Add the v8 Korean possessive / modifier aliases.
    pub enable_boundary_v8: bool,
}

impl Default for GroundedV8Config {
    fn default() -> Self {
        let mut v7 = GroundedV7Config {
            glean_person_gap: 0,
            ..Default::default()
        };
        v7.v6.v5.tie_break_model = Some(DEFAULT_TIE_BREAK_MODEL.to_string());
        Self {
            v7,
            enable_boundary_v8: true,
        }
    }
}

pub struct GroundedV8Strategy {
    cfg: GroundedV8Config,
    v7: GroundedV7Strategy,
}

impl Default for GroundedV8Strategy {
    fn default() -> Self {
        Self::new(GroundedV8Config::default())
    }
}

impl GroundedV8Strategy {
    pub fn new(cfg: GroundedV8Config) -> Self {
        Self {
            v7: GroundedV7Strategy::new(cfg.v7.clone()),
            cfg,
        }
    }

    pub fn take_stats(&self) -> Vec<DocStats> {
        self.v7.take_stats()
    }

    pub fn config(&self) -> &GroundedV8Config {
        &self.cfg
    }
}

/// Renames the strategy in JSON written straight from an earlier version's arena.
fn rename_strategy(bytes: Vec<u8>) -> Vec<u8> {
    const FROM: &[u8] = b"\"extraction_strategy\":\"grounded_v7\"";
    const TO: &[u8] = b"\"extraction_strategy\":\"grounded_v8\"";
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
impl ExtractionStrategy for GroundedV8Strategy {
    fn name(&self) -> &str {
        NAME
    }

    /// Facts Rust proved on its own (tables, symbolic sentences) are written straight from
    /// the arena, as in v5-v7.
    async fn extract_json_direct(
        &self,
        input: &PreprocessedInput,
        options: &ExtractionOptions,
        ctx: &PipelineContext,
    ) -> Result<Option<Vec<u8>>> {
        Ok(self
            .v7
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
            .v7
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
        let mut ir = self.v7.extract(input, options, ctx).await?;
        ir.meta.extraction_strategy = NAME.to_string();
        if input.modality == Modality::Text && self.cfg.enable_boundary_v8 {
            let text = borrow_full_text(input);
            let r = boundary::apply(&mut ir, &text);
            info!(
                strategy = NAME,
                file = %ctx.filename,
                possessive = r.possessive,
                modifier = r.modifier,
                "grounded_v8 boundary aliases"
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
        let b = br#"{"meta":{"extraction_strategy":"grounded_v7","x":1}}"#.to_vec();
        assert_eq!(
            rename_strategy(b),
            br#"{"meta":{"extraction_strategy":"grounded_v8","x":1}}"#.to_vec()
        );
    }

    #[test]
    fn turns_on_the_v8_levers_only() {
        let c = GroundedV8Config::default();
        assert_eq!(c.v7.glean_person_gap, 0);
        assert_eq!(
            c.v7.v6.v5.tie_break_model.as_deref(),
            Some(DEFAULT_TIE_BREAK_MODEL)
        );
        let v7 = GroundedV7Config::default();
        assert!(v7.glean_person_gap > 0 && v7.v6.v5.tie_break_model.is_none());
    }
}

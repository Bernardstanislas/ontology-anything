//! Direction check: evidence for a relation type whose `source` and `target` are swapped
//! in the user's schema.
//!
//! A model shown `TAKES (Medication -> Patient)` tends to write `ticagrelor TAKES Elliot
//! Marsh`, bending the fact to fit the schema, so strict validation passes it and nothing
//! reaches `held`. With `check_direction` the same strategy reads the input once more
//! with every relation type's ends hidden (`*`, no cardinality): it sees each relation's
//! name and description only and states each fact as the document does. A relation from
//! that read whose end types are the schema's ends reversed is added to `held` as
//! `schema_violation`, with `detail.check = "direction"`. The first read's output is kept
//! as it is; only `held` and `meta.ai_calls` grow.

use std::collections::{HashMap, HashSet};

use serde_json::json;
use tracing::{info, warn};

use super::{ExtractionStrategy, PipelineContext};
use crate::error::Result;
use crate::ir::{HeldEnds, HeldFact, HeldReason, OntologyIR};
use crate::preprocess::PreprocessedInput;
use crate::schema::{ExtractionOptions, OntologySchema, SchemaMode};

/// `detail.check` of the facts this check holds.
pub const CHECK: &str = "direction";

/// The schema with every relation type's ends hidden. `None` when no relation type has
/// two different, named ends, so a direction cannot be wrong.
pub fn blind_schema(schema: &OntologySchema) -> Option<OntologySchema> {
    if !schema
        .relation_types
        .iter()
        .any(|r| r.source != "*" && r.target != "*" && r.source != r.target)
    {
        return None;
    }
    let mut blind = schema.clone();
    for r in &mut blind.relation_types {
        r.source = "*".into();
        r.target = "*".into();
        r.cardinality = None;
    }
    Some(blind)
}

fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Runs the blind read when `options` ask for it and adds what it finds to `ir.held`.
/// A failed blind read is logged and noted in `meta.warnings`; the first read stands.
pub async fn check(
    strategy: &dyn ExtractionStrategy,
    input: &PreprocessedInput,
    options: &ExtractionOptions,
    ctx: &PipelineContext,
    ir: &mut OntologyIR,
) -> Result<()> {
    if !options.check_direction || options.schema_mode != SchemaMode::Strict {
        return Ok(());
    }
    let Some(schema) = options.ontology_schema.as_ref() else {
        return Ok(());
    };
    let Some(blind) = blind_schema(schema) else {
        return Ok(());
    };
    let mut opts = options.clone();
    opts.ontology_schema = Some(blind);
    opts.check_direction = false;
    let read = match strategy.extract(input, &opts, ctx).await {
        Ok(read) => read,
        Err(e) => {
            warn!(strategy = strategy.name(), error = %e, "direction check: blind read failed");
            ir.meta.warnings.push(format!(
                "direction check skipped: the read without relation ends failed ({e})"
            ));
            return Ok(());
        }
    };
    let added = match options.verification_policy {
        Some(policy) => held_reversed_with_policy(schema, &read, ir, policy),
        None => held_reversed(schema, &read, ir),
    };
    if let Some(n) = read.meta.ai_calls {
        ir.meta.ai_calls = Some(ir.meta.ai_calls.unwrap_or(0) + n);
    }
    info!(
        strategy = strategy.name(),
        blind_relations = read.relations.len(),
        held = added,
        "direction check done"
    );
    Ok(())
}

/// Adds to `ir.held` every relation of `read` stated against its type's direction in
/// `schema`; returns how many. A fact already held under the same type and names is
/// not added twice.
pub fn held_reversed(schema: &OntologySchema, read: &OntologyIR, ir: &mut OntologyIR) -> usize {
    let defs: HashMap<&str, (&str, &str)> = schema
        .relation_types
        .iter()
        .map(|r| (r.name.as_str(), (r.source.as_str(), r.target.as_str())))
        .collect();
    let ents: HashMap<&str, &crate::ir::Entity> =
        read.entities.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut seen: HashSet<(String, String, String)> = ir
        .held
        .iter()
        .filter(|h| h.kind == "relation")
        .filter_map(|h| {
            let (s, t) = h.name.split_once(" -> ")?;
            Some((h.fact_type.clone(), norm(s), norm(t)))
        })
        .collect();
    // The first read's relations by (type, source name, target name), to point at the
    // mirrored fact it kept.
    let names: HashMap<&str, String> = ir
        .entities
        .iter()
        .filter_map(|e| Some((e.id.as_str(), norm(&e.display_name()?))))
        .collect();
    let kept: HashMap<(String, String, String), &str> = ir
        .relations
        .iter()
        .filter_map(|r| {
            Some((
                (
                    r.relation_type.clone(),
                    names.get(r.source_id.as_str())?.clone(),
                    names.get(r.target_id.as_str())?.clone(),
                ),
                r.id.as_str(),
            ))
        })
        .collect();
    let mut add = Vec::new();
    for r in &read.relations {
        let Some(&(src, dst)) = defs.get(r.relation_type.as_str()) else {
            continue;
        };
        if src == "*" || dst == "*" || src == dst {
            continue;
        }
        let (Some(s), Some(t)) = (
            ents.get(r.source_id.as_str()),
            ents.get(r.target_id.as_str()),
        ) else {
            continue;
        };
        let fits = schema.is_a(&s.entity_type, src) && schema.is_a(&t.entity_type, dst);
        let reversed = schema.is_a(&s.entity_type, dst) && schema.is_a(&t.entity_type, src);
        if fits || !reversed {
            continue;
        }
        // The blind read numbers its entities like the first read does, so its ids may
        // name other entities there: ends are matched to the output by name instead.
        let mut ends = HeldEnds::of(r, &read.entities);
        ends.source_id = None;
        ends.target_id = None;
        let (sn, tn) = (
            ends.source_name
                .clone()
                .unwrap_or_else(|| r.source_id.clone()),
            ends.target_name
                .clone()
                .unwrap_or_else(|| r.target_id.clone()),
        );
        if !seen.insert((r.relation_type.clone(), norm(&sn), norm(&tn))) {
            continue;
        }
        let mirror = kept
            .get(&(r.relation_type.clone(), norm(&tn), norm(&sn)))
            .map(|id| id.to_string());
        add.push(HeldFact {
            kind: "relation".into(),
            fact_type: r.relation_type.clone(),
            name: format!("{sn} -> {tn}"),
            reason: HeldReason::SchemaViolation,
            confidence: r.confidence,
            provenance: r.provenance.first().cloned(),
            detail: Some(json!({
                "check": CHECK,
                "schema": { "source": src, "target": dst },
                "read": "relation ends hidden",
                "mirrored_relation_id": mirror,
            })),
            ends,
        });
    }
    let n = add.len();
    ir.held.extend(add);
    n
}

/// Same as [`held_reversed`], but enforces a [`crate::schema::VerificationPolicy`]:
///
/// * `Warn`: preserves the first read's relations and records a warning.
/// * `Hold`: removes any mirrored first-read relation from `ir.relations` so it never
///   leaks into emitted storage formats, and keeps the conflict in `ir.held`.
/// * `Reject`: removes any mirrored first-read relation from `ir.relations` and records
///   a rejection warning without keeping it in emitted storage output.
pub fn held_reversed_with_policy(
    schema: &OntologySchema,
    read: &OntologyIR,
    ir: &mut OntologyIR,
    policy: crate::schema::VerificationPolicy,
) -> usize {
    let before_held = ir.held.len();
    let added = held_reversed(schema, read, ir);
    if added == 0 {
        return 0;
    }
    let mirrored_ids: HashSet<String> = ir.held[before_held..]
        .iter()
        .filter_map(|h| {
            h.detail
                .as_ref()
                .and_then(|d| d.get("mirrored_relation_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    match policy {
        crate::schema::VerificationPolicy::Warn => {
            for h in &mut ir.held[before_held..] {
                if let Some(d) = h.detail.as_mut().and_then(|v| v.as_object_mut()) {
                    d.insert("policy".into(), json!("warn"));
                }
            }
            ir.meta.warnings.push(format!(
                "[direction][warn] {added} relation(s) had reversed direction; first-read relations kept"
            ));
        }
        crate::schema::VerificationPolicy::Hold => {
            if !mirrored_ids.is_empty() {
                ir.relations.retain(|r| !mirrored_ids.contains(&r.id));
            }
            for h in &mut ir.held[before_held..] {
                if let Some(d) = h.detail.as_mut().and_then(|v| v.as_object_mut()) {
                    d.insert("policy".into(), json!("hold"));
                    d.insert("conflict_kind".into(), json!("direction_reversal"));
                }
            }
        }
        crate::schema::VerificationPolicy::Reject => {
            if !mirrored_ids.is_empty() {
                ir.relations.retain(|r| !mirrored_ids.contains(&r.id));
            }
            ir.held.truncate(before_held);
            ir.meta.warnings.push(format!(
                "[direction][reject] {added} relation(s) rejected for direction reversal"
            ));
        }
    }
    added
}

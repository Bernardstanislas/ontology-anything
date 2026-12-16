//! Semantic preservation verification and `loss_report` generation across output
//! formats (`property_graph`, `json_ld`, `turtle`, `auto_ontology_mcp`, `neo4j_csv`,
//! `graphml`, `mermaid`) (Task 9).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ir::OntologyIR;
use crate::schema::{ConstraintKind, OutputFormat};

use super::serialize_ir_with;

/// One semantic feature that could not be represented losslessly in the target format.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LossItem {
    pub feature: String,
    pub count: usize,
    pub severity: String, // "info" | "warning" | "loss"
    pub reason: String,
}

/// Preservation and conversion-loss audit for one serialization of an [`OntologyIR`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LossReport {
    pub format: String,
    pub lossless: bool,
    pub preserves_temporal: bool,
    pub preserves_inheritance: bool,
    pub preserves_provenance: bool,
    pub preserved_features: Vec<String>,
    pub losses: Vec<LossItem>,
}

/// Serializes `ir` into `format` and computes a [`LossReport`] verifying preservation of
/// temporal metadata, inheritance (`subclass_of`), provenance/evidence, and any
/// unrepresentable semantics (such as `held` facts, `proposed_extensions`, or `disjoint_with`).
pub fn serialize_with_loss_report(
    ir: &OntologyIR,
    format: OutputFormat,
    base_iri: Option<&str>,
) -> (Value, LossReport) {
    let val = serialize_ir_with(ir, format, base_iri);
    let report = compute_loss_report(ir, format, &val);
    (val, report)
}

/// Computes a [`LossReport`] by inspecting both the source `ir` and the serialized `output`.
pub fn compute_loss_report(ir: &OntologyIR, format: OutputFormat, output: &Value) -> LossReport {
    let raw = output.to_string();

    let temporal_keys = ["valid_from", "valid_until", "as_of", "at"];
    let temporal_count = ir
        .relations
        .iter()
        .filter(|r| temporal_keys.iter().any(|k| r.properties.contains_key(*k)))
        .count()
        + ir.entities
            .iter()
            .filter(|e| temporal_keys.iter().any(|k| e.properties.contains_key(*k)))
            .count();

    let inheritance_count = ir
        .schema
        .entity_types
        .iter()
        .filter(|e| e.subclass_of.is_some())
        .count()
        + ir.schema
            .relation_types
            .iter()
            .filter(|r| r.subclass_of.is_some())
            .count();

    let provenance_count = ir
        .entities
        .iter()
        .filter(|e| e.provenance.iter().any(|p| p.evidence.is_some()))
        .count()
        + ir.relations
            .iter()
            .filter(|r| r.provenance.iter().any(|p| p.evidence.is_some()))
            .count();

    let disjoint_count = ir
        .schema
        .entity_types
        .iter()
        .filter(|e| !e.disjoint_with.is_empty())
        .count();

    let held_count = ir.held.len();
    let ext_count =
        ir.proposed_extensions.entity_types.len() + ir.proposed_extensions.relation_types.len();

    let mut preserved = Vec::new();
    let mut losses = Vec::new();

    // Check temporal preservation in output (avoid matching bare "at" inside "format")
    let preserves_temporal = if temporal_count == 0 {
        true
    } else {
        raw.contains("valid_from")
            || raw.contains("valid_until")
            || raw.contains("as_of")
            || raw.contains("\"at\"")
            || raw.contains("oa:at")
    };
    if preserves_temporal {
        if temporal_count > 0 {
            preserved.push("temporal_intervals".into());
        }
    } else {
        losses.push(LossItem {
            feature: "temporal_intervals".into(),
            count: temporal_count,
            severity: "loss".into(),
            reason: format!(
                "{} format dropped temporal qualifiers (valid_from/valid_until/as_of)",
                format.as_str()
            ),
        });
    }

    // Check inheritance (`subclass_of` / `rdfs:subClassOf` / `rdfs:subPropertyOf`)
    let preserves_inheritance = if inheritance_count == 0 {
        true
    } else {
        raw.contains("subclass_of") || raw.contains("subClassOf") || raw.contains("subPropertyOf")
    };
    if preserves_inheritance {
        if inheritance_count > 0 {
            preserved.push("inheritance".into());
        }
    } else {
        losses.push(LossItem {
            feature: "inheritance".into(),
            count: inheritance_count,
            severity: "loss".into(),
            reason: format!(
                "{} format does not encode schema subclass_of / subPropertyOf hierarchy",
                format.as_str()
            ),
        });
    }

    // Check provenance/evidence preservation
    let preserves_provenance = if provenance_count == 0 {
        true
    } else {
        raw.contains("evidence") || raw.contains("_evidence") || raw.contains("provenance")
    };
    if preserves_provenance {
        if provenance_count > 0 {
            preserved.push("provenance_evidence".into());
        }
    } else {
        losses.push(LossItem {
            feature: "provenance_evidence".into(),
            count: provenance_count,
            severity: "loss".into(),
            reason: format!(
                "{} format omits verbatim provenance evidence quotes",
                format.as_str()
            ),
        });
    }

    // Check disjointness preservation
    if disjoint_count > 0 {
        let has_disjoint = raw.contains("disjoint_with") || raw.contains("disjointWith");
        if has_disjoint {
            preserved.push("disjoint_with".into());
        } else {
            losses.push(LossItem {
                feature: "disjoint_with".into(),
                count: disjoint_count,
                severity: "warning".into(),
                reason: format!(
                    "{} format does not carry owl:disjointWith axioms",
                    format.as_str()
                ),
            });
        }
    }

    // Relation rules: `disjoint_with` on relation types (`owl:propertyDisjointWith`),
    // `property_chain` (`owl:propertyChainAxiom`) and `asymmetric` (`owl:AsymmetricProperty`).
    let constraint_count = |kind: ConstraintKind| {
        ir.schema
            .constraints
            .iter()
            .filter(|c| ConstraintKind::parse(&c.kind) == Some(kind))
            .count()
    };
    let relation_rules = [
        (
            "property_disjoint_with",
            ir.schema
                .relation_types
                .iter()
                .filter(|r| !r.disjoint_with.is_empty())
                .count(),
            ["propertyDisjointWith", "\"disjoint_with\""],
            "owl:propertyDisjointWith",
        ),
        (
            "property_chain",
            constraint_count(ConstraintKind::PropertyChain),
            ["propertyChainAxiom", "\"property_chain\""],
            "owl:propertyChainAxiom",
        ),
        (
            "asymmetric",
            constraint_count(ConstraintKind::Asymmetric),
            ["AsymmetricProperty", "\"asymmetric\""],
            "owl:AsymmetricProperty",
        ),
    ];
    for (feature, count, marks, axiom) in relation_rules {
        if count == 0 {
            continue;
        }
        if marks.iter().any(|m| raw.contains(m)) {
            preserved.push(feature.into());
        } else {
            losses.push(LossItem {
                feature: feature.into(),
                count,
                severity: "warning".into(),
                reason: format!("{} format does not carry {axiom} axioms", format.as_str()),
            });
        }
    }

    // Check held facts preservation
    if held_count > 0 {
        let has_held = raw.contains("\"held\"") || raw.contains("held_facts");
        if has_held {
            preserved.push("held_facts".into());
        } else {
            losses.push(LossItem {
                feature: "held_facts".into(),
                count: held_count,
                severity: "info".into(),
                reason: format!(
                    "{} format omits withheld/held candidate facts (storage-only projection)",
                    format.as_str()
                ),
            });
        }
    }

    // Check proposed_extensions preservation
    if ext_count > 0 {
        if raw.contains("proposed_extensions") {
            preserved.push("proposed_extensions".into());
        } else {
            losses.push(LossItem {
                feature: "proposed_extensions".into(),
                count: ext_count,
                severity: "info".into(),
                reason: format!(
                    "{} format does not emit hybrid proposed_extensions",
                    format.as_str()
                ),
            });
        }
    }

    let lossless = losses.is_empty();
    LossReport {
        format: format.as_str().to_string(),
        lossless,
        preserves_temporal,
        preserves_inheritance,
        preserves_provenance,
        preserved_features: preserved,
        losses,
    }
}

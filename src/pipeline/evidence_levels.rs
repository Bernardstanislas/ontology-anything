//! Layered evidence & logical verification (`L0`..`L4`) with explicit conflict
//! classification and `warn` / `hold` / `reject` enforcement policies (Task 2).
//!
//! * `L0`: unchecked pass-through.
//! * `L1`: citation match (quote + entity mentions grounded in source).
//! * `L2`: semantic support (negation, direction reversal, same-type relation disambiguation,
//!   and citation/verification failures).
//! * `L3`: independent source corroboration (multiple distinct files/chunks or non-overlapping
//!   spans).
//! * `L4`: logical & schema verification (disjointness, cardinality, temporal overlap,
//!   irreflexivity, and schema constraints via [`crate::pipeline::validator::validate_graph`]).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ir::{Entity, HeldEnds, HeldFact, HeldReason, OntologyIR, Relation};
use crate::pipeline::schema_driven::recover::{has_negation, normalize_schema_label};
use crate::pipeline::validator::validate_graph;
use crate::schema::{OntologySchema, SchemaMode, VerificationLevel, VerificationPolicy};
use crate::serializer::auto_ontology_mcp::relations_temporally_conflict;

/// Specific category of verification issue detected on a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    Negation,
    DirectionReversal,
    SameTypeRelation,
    VerificationFailure,
    SingleSourceOnly,
    LogicalViolation,
}

impl ConflictKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ConflictKind::Negation => "negation",
            ConflictKind::DirectionReversal => "direction_reversal",
            ConflictKind::SameTypeRelation => "same_type_relation",
            ConflictKind::VerificationFailure => "verification_failure",
            ConflictKind::SingleSourceOnly => "single_source_only",
            ConflictKind::LogicalViolation => "logical_violation",
        }
    }
}

/// One diagnostic finding produced by [`apply_verification`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VerificationFinding {
    pub item_kind: String,
    pub item_id: String,
    pub fact_type: String,
    pub level: VerificationLevel,
    pub conflict_kind: ConflictKind,
    pub policy_applied: VerificationPolicy,
    pub message: String,
}

/// Summary report returned by [`apply_verification`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct VerificationReport {
    pub level: VerificationLevel,
    pub policy: VerificationPolicy,
    pub findings: Vec<VerificationFinding>,
    pub warned: usize,
    pub held: usize,
    pub rejected: usize,
}

fn entity_name(entities: &HashMap<&str, &Entity>, id: &str) -> String {
    entities
        .get(id)
        .and_then(|e| e.display_name())
        .unwrap_or_else(|| id.to_string())
}

fn quote_for_relation(r: &Relation) -> Option<&str> {
    r.provenance
        .iter()
        .find_map(|p| p.evidence.as_deref())
        .filter(|s| !s.trim().is_empty())
}

/// Detects whether a relation's evidence clause expresses the opposite direction of
/// `(source -> target)` for common asymmetric directional verbs.
fn looks_direction_reversed(r: &Relation, src_name: &str, dst_name: &str, quote: &str) -> bool {
    let q_low = quote.to_lowercase();
    let s_low = src_name.to_lowercase();
    let t_low = dst_name.to_lowercase();
    let (Some(si), Some(ti)) = (q_low.find(&s_low), q_low.find(&t_low)) else {
        return false;
    };
    let rel = normalize_schema_label(&r.relation_type);
    let (between, src_first) = if si < ti && si + s_low.len() <= ti {
        (&q_low[si + s_low.len()..ti], true)
    } else if ti < si && ti + t_low.len() <= si {
        (&q_low[ti + t_low.len()..si], false)
    } else {
        return false;
    };

    // Passive "X was founded by Y" / "X is owned by Y":
    // If relation is `founded` (Founder -> Org) or `employs` (Org -> Person) or `parent_of`,
    // then `src` before `by` + `dst` after `by` means the direction is inverted.
    if rel.contains("founded by") || rel.contains("subsidiary") {
        // Expected: Org -> Founder/Parent. If text says "<Founder> founded <Org>" with src_first,
        // or "<Target> founded by <Source>" with !src_first, it is reversed.
        if src_first && between.contains(" founded ") && !between.contains(" founded by ") {
            return true;
        }
        if !src_first && (between.contains(" founded by ") || between.contains(" subsidiary of ")) {
            return true;
        }
    } else if rel == "founded" || rel == "employs" || rel == "parent of" || rel == "takes" {
        // Active relation: expected Source acts on Target.
        // If text says "<Source> is employed by <Target>" or "<Target> employs/takes <Source>",
        // the endpoints are reversed.
        if src_first
            && (between.contains(" employed by ")
                || between.contains(" works for ")
                || between.contains(" founded by ")
                || between.contains(" taken by "))
        {
            return true;
        }
        if !src_first
            && (between.contains(" takes ")
                || between.contains(" employs ")
                || between.contains(" founded "))
            && !between.contains(" by ")
        {
            return true;
        }
    } else if rel.contains("works for") || rel.contains("reports to") {
        // Expected: Person -> Org/Manager.
        if !src_first && (between.contains(" works for ") || between.contains(" reports to ")) {
            return true;
        }
        if src_first && (between.contains(" employs ") || between.contains(" manages ")) {
            return true;
        }
    }
    false
}

/// Counts how many independent sources/chunks/non-overlapping spans corroborate a relation.
fn independent_source_count(r: &Relation) -> usize {
    let mut keys: HashSet<String> = HashSet::new();
    for p in &r.provenance {
        if let Some(ref f) = p.doc.file {
            keys.insert(format!("file:{f}"));
        } else if let Some(cid) = p.chunk_id {
            let span_bucket = p.char_start.map(|s| s / 200).unwrap_or(0);
            keys.insert(format!("chunk:{cid}:b{span_bucket}"));
        } else if let Some(ref ev) = p.evidence {
            keys.insert(format!("ev:{}", ev.trim().to_lowercase()));
        }
    }
    keys.len()
}

/// Applies `level` (`L0`..`L4`) verification to `ir` against `source` and `schema`,
/// enforcing `policy` (`Warn`, `Hold`, or `Reject`).
///
/// Under `Hold` and `Reject`, any failing relation is removed from `ir.relations` so it
/// cannot leak into emitted storage formats (`property_graph`, `json_ld`, `turtle`,
/// `auto_ontology_mcp`).
pub fn apply_verification(
    ir: &mut OntologyIR,
    schema: Option<&OntologySchema>,
    source: &str,
    level: VerificationLevel,
    policy: VerificationPolicy,
) -> VerificationReport {
    let mut report = VerificationReport {
        level,
        policy,
        ..Default::default()
    };
    if level == VerificationLevel::L0 {
        return report;
    }

    let source_low = source.to_lowercase();
    let ent_map: HashMap<&str, &Entity> = ir.entities.iter().map(|e| (e.id.as_str(), e)).collect();

    // Map relation_id -> first detected (level, ConflictKind, message).
    let mut rel_issues: HashMap<String, (VerificationLevel, ConflictKind, String)> = HashMap::new();
    // Map entity_id -> first detected (level, ConflictKind, code, message).
    let mut ent_issues: HashMap<String, (VerificationLevel, ConflictKind, String, String)> =
        HashMap::new();

    for r in &ir.relations {
        let quote = quote_for_relation(r);
        let src_name = entity_name(&ent_map, &r.source_id);
        let dst_name = entity_name(&ent_map, &r.target_id);

        // L1: Citation match
        if level >= VerificationLevel::L1 {
            let cited_ok = r.provenance.iter().any(|p| p.verified == Some(true))
                || quote
                    .is_some_and(|q| !source.is_empty() && source_low.contains(&q.to_lowercase()));
            if !cited_ok {
                rel_issues.entry(r.id.clone()).or_insert((
                    VerificationLevel::L1,
                    ConflictKind::VerificationFailure,
                    format!(
                        "relation '{}' ({} -> {}) lacks a verified citation in the source",
                        r.relation_type, src_name, dst_name
                    ),
                ));
                continue;
            }
        }

        // L2: Semantic support (negation, direction reversal, same-type relation ambiguity)
        if level >= VerificationLevel::L2 {
            if let Some(q) = quote {
                if has_negation(q) {
                    rel_issues.entry(r.id.clone()).or_insert((
                        VerificationLevel::L2,
                        ConflictKind::Negation,
                        format!(
                            "relation '{}' ({} -> {}) is negated in evidence: {:?}",
                            r.relation_type, src_name, dst_name, q
                        ),
                    ));
                    continue;
                }
                if looks_direction_reversed(r, &src_name, &dst_name, q) {
                    rel_issues.entry(r.id.clone()).or_insert((
                        VerificationLevel::L2,
                        ConflictKind::DirectionReversal,
                        format!(
                            "relation '{}' ({} -> {}) reverses the direction stated in evidence: {:?}",
                            r.relation_type, src_name, dst_name, q
                        ),
                    ));
                    continue;
                }
            }

            // Same-type relation check (e.g. Person -> Person or Org -> Org):
            // self-loops or ambiguous undirected mentions without clear asymmetric cue.
            if let (Some(se), Some(te)) = (
                ent_map.get(r.source_id.as_str()),
                ent_map.get(r.target_id.as_str()),
            ) {
                if se.entity_type == te.entity_type {
                    if r.source_id == r.target_id {
                        rel_issues.entry(r.id.clone()).or_insert((
                            VerificationLevel::L2,
                            ConflictKind::SameTypeRelation,
                            format!(
                                "same-type self-relation '{}' ({} -> {}) is invalid",
                                r.relation_type, src_name, dst_name
                            ),
                        ));
                        continue;
                    }
                    // Check if the reverse relation also exists in `ir.relations` for an asymmetric
                    // type at an overlapping time (a past edge next to a current one is fine).
                    let has_reverse = ir.relations.iter().any(|other| {
                        other.id != r.id
                            && other.relation_type == r.relation_type
                            && other.source_id == r.target_id
                            && other.target_id == r.source_id
                            && relations_temporally_conflict(&other.properties, &r.properties)
                    });
                    if has_reverse {
                        rel_issues.entry(r.id.clone()).or_insert((
                            VerificationLevel::L2,
                            ConflictKind::SameTypeRelation,
                            format!(
                                "conflicting bidirectional same-type relation '{}' between '{}' and '{}'",
                                r.relation_type, src_name, dst_name
                            ),
                        ));
                        continue;
                    }
                }
            }
        }

        // L3: Independent source corroboration
        if level >= VerificationLevel::L3 && independent_source_count(r) < 2 {
            rel_issues.entry(r.id.clone()).or_insert((
                VerificationLevel::L3,
                ConflictKind::SingleSourceOnly,
                format!(
                    "relation '{}' ({} -> {}) has only {} supporting source(s); L3 requires >= 2 independent sources",
                    r.relation_type,
                    src_name,
                    dst_name,
                    independent_source_count(r)
                ),
            ));
            continue;
        }
    }

    // L4: Logical & schema verification
    if level >= VerificationLevel::L4 {
        let effective_schema = schema.unwrap_or(&ir.schema);
        let violations = validate_graph(
            effective_schema,
            SchemaMode::Strict,
            &ir.entities,
            &ir.relations,
        );
        for v in violations {
            if v.item_kind == "relation" {
                rel_issues.entry(v.item_id.clone()).or_insert((
                    VerificationLevel::L4,
                    ConflictKind::LogicalViolation,
                    format!("{}: {}", v.code, v.message),
                ));
            } else if v.item_kind == "entity" {
                ent_issues.entry(v.item_id.clone()).or_insert((
                    VerificationLevel::L4,
                    ConflictKind::LogicalViolation,
                    v.code.clone(),
                    format!("{}: {}", v.code, v.message),
                ));
            }
        }
    }

    if ent_issues.is_empty() && rel_issues.is_empty() {
        return report;
    }

    // Enforce policy on entity violations (`warn`, `hold`, `reject`).
    let mut removed_entity_ids: HashSet<String> = HashSet::new();
    let mut removed_entity_info: HashMap<String, (String, String)> = HashMap::new();
    if !ent_issues.is_empty() {
        let mut kept_entities = Vec::with_capacity(ir.entities.len());
        for e in std::mem::take(&mut ir.entities) {
            if let Some((lvl, kind, code, msg)) = ent_issues.get(&e.id) {
                let finding = VerificationFinding {
                    item_kind: "entity".into(),
                    item_id: e.id.clone(),
                    fact_type: e.entity_type.clone(),
                    level: *lvl,
                    conflict_kind: *kind,
                    policy_applied: policy,
                    message: msg.clone(),
                };
                report.findings.push(finding);
                match policy {
                    VerificationPolicy::Warn => {
                        report.warned += 1;
                        ir.meta.warnings.push(format!(
                            "[{}][{}][warn] {}",
                            lvl.as_str(),
                            kind.as_str(),
                            msg
                        ));
                        kept_entities.push(e);
                    }
                    VerificationPolicy::Hold => {
                        report.held += 1;
                        let name = e.display_name().unwrap_or_else(|| e.id.clone());
                        removed_entity_ids.insert(e.id.clone());
                        removed_entity_info
                            .insert(e.id.clone(), (e.entity_type.clone(), name.clone()));
                        let reason = match code.as_str() {
                            "DISJOINT_TYPE_CONFLICT" => HeldReason::TypeConflict,
                            "CONSTRAINT_UNIQUE" => HeldReason::Conflict,
                            _ => HeldReason::SchemaViolation,
                        };
                        ir.held.push(HeldFact {
                            kind: "entity".into(),
                            fact_type: e.entity_type.clone(),
                            name,
                            reason,
                            confidence: e.confidence,
                            provenance: e.provenance.first().cloned(),
                            detail: Some(json!({
                                "level": lvl.as_str(),
                                "conflict_kind": kind.as_str(),
                                "policy": policy.as_str(),
                                "code": code,
                                "message": msg,
                            })),
                            ends: HeldEnds::default(),
                        });
                    }
                    VerificationPolicy::Reject => {
                        report.rejected += 1;
                        let name = e.display_name().unwrap_or_else(|| e.id.clone());
                        removed_entity_ids.insert(e.id.clone());
                        removed_entity_info.insert(e.id.clone(), (e.entity_type.clone(), name));
                        ir.meta.warnings.push(format!(
                            "[{}][{}][reject] {}",
                            lvl.as_str(),
                            kind.as_str(),
                            msg
                        ));
                    }
                }
            } else {
                kept_entities.push(e);
            }
        }
        ir.entities = kept_entities;
    }

    // Any relation referencing a removed entity becomes a dangling edge and must be
    // held or rejected together with the entity so no output format emits broken edges.
    if !removed_entity_ids.is_empty() {
        let kept_map: HashMap<&str, &Entity> =
            ir.entities.iter().map(|e| (e.id.as_str(), e)).collect();
        let display_for = |id: &str| -> String {
            if let Some(e) = kept_map.get(id) {
                e.display_name().unwrap_or_else(|| id.to_string())
            } else if let Some((_, name)) = removed_entity_info.get(id) {
                name.clone()
            } else {
                id.to_string()
            }
        };
        for r in &ir.relations {
            if removed_entity_ids.contains(&r.source_id)
                || removed_entity_ids.contains(&r.target_id)
            {
                let src_name = display_for(&r.source_id);
                let dst_name = display_for(&r.target_id);
                rel_issues.entry(r.id.clone()).or_insert((
                    VerificationLevel::L4,
                    ConflictKind::LogicalViolation,
                    format!(
                        "DANGLING_EDGE: relation '{}' ({} -> {}) references a removed entity",
                        r.id, src_name, dst_name
                    ),
                ));
            }
        }
    }

    // Enforce policy on relation violations (`warn`, `hold`, `reject`).
    let mut kept_relations = Vec::with_capacity(ir.relations.len());
    for r in std::mem::take(&mut ir.relations) {
        if let Some((lvl, kind, msg)) = rel_issues.get(&r.id) {
            let finding = VerificationFinding {
                item_kind: "relation".into(),
                item_id: r.id.clone(),
                fact_type: r.relation_type.clone(),
                level: *lvl,
                conflict_kind: *kind,
                policy_applied: policy,
                message: msg.clone(),
            };
            report.findings.push(finding);
            match policy {
                VerificationPolicy::Warn => {
                    report.warned += 1;
                    ir.meta.warnings.push(format!(
                        "[{}][{}][warn] {}",
                        lvl.as_str(),
                        kind.as_str(),
                        msg
                    ));
                    kept_relations.push(r);
                }
                VerificationPolicy::Hold => {
                    report.held += 1;
                    let mut ends = HeldEnds::of(&r, &ir.entities);
                    if let Some((ty, name)) = removed_entity_info.get(&r.source_id) {
                        ends.source_id = None;
                        ends.source_type = Some(ty.clone());
                        ends.source_name = Some(name.clone());
                    }
                    if let Some((ty, name)) = removed_entity_info.get(&r.target_id) {
                        ends.target_id = None;
                        ends.target_type = Some(ty.clone());
                        ends.target_name = Some(name.clone());
                    }
                    let reason = match kind {
                        ConflictKind::VerificationFailure => HeldReason::EvidenceNotFound,
                        ConflictKind::Negation
                        | ConflictKind::DirectionReversal
                        | ConflictKind::SameTypeRelation => HeldReason::Conflict,
                        ConflictKind::SingleSourceOnly => HeldReason::LowAgreement,
                        ConflictKind::LogicalViolation => HeldReason::SchemaViolation,
                    };
                    ir.held.push(HeldFact {
                        kind: "relation".into(),
                        fact_type: r.relation_type.clone(),
                        name: format!(
                            "{} -> {}",
                            ends.source_name.as_deref().unwrap_or(&r.source_id),
                            ends.target_name.as_deref().unwrap_or(&r.target_id)
                        ),
                        reason,
                        confidence: r.confidence,
                        provenance: r.provenance.first().cloned(),
                        detail: Some(json!({
                            "level": lvl.as_str(),
                            "conflict_kind": kind.as_str(),
                            "policy": policy.as_str(),
                            "message": msg,
                        })),
                        ends,
                    });
                }
                VerificationPolicy::Reject => {
                    report.rejected += 1;
                    ir.meta.warnings.push(format!(
                        "[{}][{}][reject] {}",
                        lvl.as_str(),
                        kind.as_str(),
                        msg
                    ));
                }
            }
        } else {
            kept_relations.push(r);
        }
    }
    ir.relations = kept_relations;
    report
}

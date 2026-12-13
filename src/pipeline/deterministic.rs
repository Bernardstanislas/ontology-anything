//! Results for input parts whose facts were read without a model (source code, chat
//! exports, calendars, contacts, GeoJSON, GPX). Every strategy gets the same result: the
//! facts fitted to the request's schema mode, with zero model calls.

use std::collections::{BTreeMap, HashSet};

use tracing::{debug, info};

use crate::ir::{
    ExtractionMeta, Modality, OntologyIR, ProposedEntityType, ProposedExtensions,
    ProposedRelationType, SourceMetadata,
};
use crate::preprocess::Prebuilt;
use crate::schema::{
    EntityTypeDef, ExtractionOptions, OntologySchema, RelationTypeDef, SchemaMode,
};

/// `model_used` of a result no model touched.
pub const DETERMINISTIC_MODEL: &str = "deterministic";

fn entity_def(name: &str) -> EntityTypeDef {
    EntityTypeDef {
        name: name.to_string(),
        description: None,
        properties: BTreeMap::new(),
        keys: Vec::new(),
        synonyms: Vec::new(),
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        disjoint_with: Vec::new(),
    }
}

fn relation_def(name: &str, source: &str, target: &str) -> RelationTypeDef {
    RelationTypeDef {
        name: name.to_string(),
        description: None,
        source: source.to_string(),
        target: target.to_string(),
        properties: BTreeMap::new(),
        cardinality: None,
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
    }
}

/// The schema type a fact type maps to: same name (any case) or a listed synonym.
fn schema_entity<'a>(schema: &'a OntologySchema, ty: &str) -> Option<&'a str> {
    schema
        .entity_types
        .iter()
        .find(|t| {
            t.name.eq_ignore_ascii_case(ty) || t.synonyms.iter().any(|s| s.eq_ignore_ascii_case(ty))
        })
        .map(|t| t.name.as_str())
}

fn schema_relation<'a>(
    schema: &'a OntologySchema,
    ty: &str,
    src: &str,
    dst: &str,
) -> Option<&'a str> {
    schema
        .relation_types
        .iter()
        .find(|r| {
            r.name.eq_ignore_ascii_case(ty)
                && r.source.eq_ignore_ascii_case(src)
                && r.target.eq_ignore_ascii_case(dst)
        })
        .map(|r| r.name.as_str())
}

/// The prebuilt facts as a result. `user_schema` is the schema the caller sent (not one a
/// strategy induced from an earlier part).
pub fn prebuilt_ir(
    p: Prebuilt,
    options: &ExtractionOptions,
    user_schema: Option<&OntologySchema>,
    strategy: &str,
    provider: &str,
    file: &str,
) -> OntologyIR {
    let started = std::time::Instant::now();
    let (mut entities, mut relations) = (p.entities, p.relations);
    let (before_e, before_r) = (entities.len(), relations.len());
    let mut ext = ProposedExtensions::default();
    let schema = match (options.schema_mode, user_schema) {
        (SchemaMode::Strict, Some(s)) => {
            entities.retain_mut(|e| match schema_entity(s, &e.entity_type) {
                Some(t) => {
                    e.entity_type = t.to_string();
                    true
                }
                None => false,
            });
            let kept: BTreeMap<&str, &str> = entities
                .iter()
                .map(|e| (e.id.as_str(), e.entity_type.as_str()))
                .collect();
            let mut keep_rel = Vec::with_capacity(relations.len());
            for mut r in relations {
                let (Some(st), Some(tt)) = (
                    kept.get(r.source_id.as_str()),
                    kept.get(r.target_id.as_str()),
                ) else {
                    continue;
                };
                if let Some(name) = schema_relation(s, &r.relation_type, st, tt) {
                    r.relation_type = name.to_string();
                    keep_rel.push(r);
                }
            }
            relations = keep_rel;
            s.clone()
        }
        (mode, user) => {
            let mut schema = user.cloned().unwrap_or_default();
            let types: BTreeMap<&str, &str> = entities
                .iter()
                .map(|e| (e.id.as_str(), e.entity_type.as_str()))
                .collect();
            let mut new_entity: Vec<String> = Vec::new();
            for e in &entities {
                if schema_entity(&schema, &e.entity_type).is_none()
                    && !new_entity.contains(&e.entity_type)
                {
                    new_entity.push(e.entity_type.clone());
                }
            }
            let mut new_rel: Vec<(String, String, String)> = Vec::new();
            let mut seen: HashSet<(String, String, String)> = HashSet::new();
            for r in &relations {
                let (Some(st), Some(tt)) = (
                    types.get(r.source_id.as_str()),
                    types.get(r.target_id.as_str()),
                ) else {
                    continue;
                };
                let key = (r.relation_type.clone(), st.to_string(), tt.to_string());
                if schema_relation(&schema, &key.0, st, tt).is_none() && seen.insert(key.clone()) {
                    new_rel.push(key);
                }
            }
            if mode == SchemaMode::Hybrid && user.is_some() {
                // Keep the facts; report the types the schema lacks as proposals.
                ext.entity_types = new_entity
                    .into_iter()
                    .map(|name| ProposedEntityType {
                        name,
                        description: Some("read deterministically from the source".to_string()),
                        suggested_entities: Vec::new(),
                    })
                    .collect();
                ext.relation_types = new_rel
                    .into_iter()
                    .map(|(name, source, target)| ProposedRelationType {
                        name,
                        source,
                        target,
                        description: None,
                    })
                    .collect();
            } else {
                schema
                    .entity_types
                    .extend(new_entity.iter().map(|n| entity_def(n)));
                schema
                    .relation_types
                    .extend(new_rel.iter().map(|(n, s, t)| relation_def(n, s, t)));
            }
            schema
        }
    };
    if entities.len() < before_e || relations.len() < before_r {
        debug!(
            file,
            dropped_entities = before_e - entities.len(),
            dropped_relations = before_r - relations.len(),
            "strict schema: facts of other types dropped"
        );
    }
    info!(
        file,
        strategy,
        entities = entities.len(),
        relations = relations.len(),
        "deterministic facts used; no model called"
    );
    OntologyIR {
        meta: ExtractionMeta {
            source_blake3: Default::default(),
            source_tags: Default::default(),
            verifier: Default::default(),
            input_modality: Modality::Text,
            schema_mode: options.schema_mode,
            extraction_strategy: strategy.to_string(),
            cache_hit: false,
            provider: provider.to_string(),
            model_used: DETERMINISTIC_MODEL.to_string(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            cost_usd: Some(0.0),
            tokens_in: Some(0),
            tokens_out: Some(0),
            ai_calls: Some(0),
            route: Some("deterministic".to_string()),
            warnings: Vec::new(),
            partial: false,
        },
        schema,
        entities,
        relations,
        proposed_extensions: ext,
        source: SourceMetadata {
            title: options
                .source_title
                .clone()
                .unwrap_or_else(|| file.to_string()),
            kind: "structured".to_string(),
            ..SourceMetadata::default()
        },
        passages: Vec::new(),
        glossary: Vec::new(),
        held: Vec::new(),
    }
}

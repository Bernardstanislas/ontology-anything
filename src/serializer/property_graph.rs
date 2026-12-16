use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;

use super::auto_ontology_mcp::{relation_key_name, store_names, StoreNames};
use crate::ir::{Entity, ExtractionMeta, HeldFact, OntologyIR, ProposedExtensions, Relation};
use crate::schema::{EntityTypeDef, OntologySchema, RelationTypeDef, SchemaConstraint, SchemaMode};

/// The format's name, stated in `meta.contract` so a reader (Meta Ontology Lean, a
/// graph loader) can check what it was handed. `tests/fixtures/property_graph/` keeps an
/// example whose shape `tests/property_graph_contract.rs` pins.
pub const CONTRACT: &str = "ontology-anything-property-graph";
/// Version of that shape, stated in `meta.contract_version`. A new key raises the minor
/// number and keeps every older key; renaming or removing a key raises the major number.
/// 1.1 adds `schema.entity_types[].auto_ontology_mcp`: the table and column names the
/// same input gets in the `auto_ontology_mcp` output. 1.2 adds `source_id`, `target_id`,
/// `source_type`, `target_type`, `source_name` and `target_name` to each `held[]` relation
/// (ids only for ends that are in `entities`). 1.3 adds `status` (`superseded` or
/// `retracted`) and `retracted_reason` to an entity or relation the source corrected or
/// withdrew; a current fact has neither. Keys under `schema` follow the schema
/// file: an optional rule key (`disjoint_with`, a property's `unit`, `same_as`...) is
/// written only when the input schema states it, so it does not change the version.
pub const CONTRACT_VERSION: &str = "1.3";

/// `meta` with the contract name and version first.
#[derive(Serialize)]
struct Meta<'a> {
    contract: &'static str,
    contract_version: &'static str,
    #[serde(flatten)]
    run: &'a ExtractionMeta,
}

fn meta(m: &ExtractionMeta) -> Meta<'_> {
    Meta {
        contract: CONTRACT,
        contract_version: CONTRACT_VERSION,
        run: m,
    }
}

/// One entity type with the store names auto-ontology-mcp gives it.
#[derive(Serialize)]
struct EntityTypeOut<'a> {
    #[serde(flatten)]
    def: &'a EntityTypeDef,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_ontology_mcp: Option<&'a StoreNames>,
}

/// The schema as written in `property_graph`: [`OntologySchema`] plus, on each entity
/// type, `auto_ontology_mcp: {table, columns}` from [`store_names`], so readers join on
/// the store's real names instead of guessing them.
#[derive(Serialize)]
struct SchemaOut<'a> {
    entity_types: Vec<EntityTypeOut<'a>>,
    relation_types: Cow<'a, [RelationTypeDef]>,
    constraints: &'a [SchemaConstraint],
}

fn schema_out<'a>(schema: &'a OntologySchema, names: &'a [StoreNames]) -> SchemaOut<'a> {
    let by_type: HashMap<&str, &StoreNames> =
        names.iter().map(|n| (n.entity_type.as_str(), n)).collect();
    SchemaOut {
        entity_types: schema
            .entity_types
            .iter()
            .map(|def| EntityTypeOut {
                def,
                auto_ontology_mcp: by_type.get(def.name.as_str()).copied(),
            })
            .collect(),
        relation_types: keyed_relations(&schema.relation_types, names),
        constraints: &schema.constraints,
    }
}

/// The relation types, each multi-column key named as auto-ontology-mcp names it
/// (`key_name`) when the schema gave its pairs but no name.
fn keyed_relations<'a>(
    rels: &'a [RelationTypeDef],
    names: &[StoreNames],
) -> Cow<'a, [RelationTypeDef]> {
    if !rels
        .iter()
        .any(|r| !r.key_columns.is_empty() && r.key_name.is_none())
    {
        return Cow::Borrowed(rels);
    }
    Cow::Owned(
        rels.iter()
            .map(|r| {
                let mut r = r.clone();
                if r.key_name.is_none() {
                    r.key_name = relation_key_name(&r, names);
                }
                r
            })
            .collect(),
    )
}

/// Text of a scalar property, so a key stored as a number matches a `name` stored as text.
fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn type_named<'a>(schema: &'a OntologySchema, name: &str) -> Option<&'a EntityTypeDef> {
    schema.entity_types.iter().find(|e| e.name == name)
}

/// True when `ty` or an ancestor declares `name` itself, rather than receiving the
/// synthetic property the OWL reader adds.
fn declares_name(schema: &OntologySchema, ty: &str) -> bool {
    let mut cur = Some(ty);
    for _ in 0..=schema.entity_types.len() {
        let Some(t) = cur else { return false };
        let Some(et) = type_named(schema, t) else {
            return false;
        };
        if et.properties.contains_key("name") && !et.implied_name {
            return true;
        }
        cur = et.subclass_of.as_deref();
    }
    false
}

fn ancestor_declares_name(schema: &OntologySchema, ty: &str) -> bool {
    let Some(start) = type_named(schema, ty) else {
        return false;
    };
    start
        .subclass_of
        .as_deref()
        .is_some_and(|p| declares_name(schema, p))
}

fn keys_of(schema: &OntologySchema, ty: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut cur = Some(ty);
    for _ in 0..=schema.entity_types.len() {
        let Some(t) = cur else { break };
        let Some(et) = type_named(schema, t) else {
            break;
        };
        for k in &et.keys {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        cur = et.subclass_of.as_deref();
    }
    keys
}

/// Drops a `name` the strict `property_graph` reader would not find in the source file:
/// the type never declares `name`, and the value is the text of another key. The IR the
/// caller still holds is left as it is; merge and record titles keep using it.
fn strip_implied_names(ir: &mut OntologyIR) {
    if ir.meta.schema_mode != SchemaMode::Strict {
        return;
    }
    if !ir.schema.entity_types.iter().any(|e| e.implied_name) {
        return;
    }
    for e in &mut ir.entities {
        if declares_name(&ir.schema, &e.entity_type) {
            continue;
        }
        let Some(name) = e.properties.get("name").and_then(scalar_text) else {
            continue;
        };
        let made_from_key = keys_of(&ir.schema, &e.entity_type).iter().any(|k| {
            k != "name"
                && e.properties.get(k).and_then(scalar_text).as_deref() == Some(name.as_str())
        });
        if made_from_key {
            e.properties.remove("name");
        }
    }
    let drop_name: Vec<String> = ir
        .schema
        .entity_types
        .iter()
        .filter(|et| {
            et.implied_name
                && !ancestor_declares_name(&ir.schema, &et.name)
                && et.keys.iter().any(|k| k != "name")
        })
        .map(|et| et.name.clone())
        .collect();
    for et in &mut ir.schema.entity_types {
        if drop_name.iter().any(|n| n == &et.name) {
            et.properties.remove("name");
        }
    }
}

fn publish(ir: &OntologyIR) -> Cow<'_, OntologyIR> {
    if ir.meta.schema_mode != SchemaMode::Strict
        || !ir.schema.entity_types.iter().any(|e| e.implied_name)
    {
        return Cow::Borrowed(ir);
    }
    let mut owned = ir.clone();
    strip_implied_names(&mut owned);
    Cow::Owned(owned)
}

pub fn serialize(ir: &OntologyIR) -> Value {
    let published = publish(ir);
    let ir = published.as_ref();
    let names = store_names(ir);
    let mut root = json!({
        "meta": meta(&ir.meta),
        "schema": schema_out(&ir.schema, &names),
        "entities": ir.entities,
        "relations": ir.relations
    });

    if ir.meta.schema_mode == SchemaMode::Hybrid || !ir.proposed_extensions.is_empty() {
        root["proposed_extensions"] = serde_json::to_value(&ir.proposed_extensions)
            .unwrap_or_else(|_| json!({ "entity_types": [], "relation_types": [] }));
    }

    if !ir.held.is_empty() {
        root["held"] = serde_json::to_value(&ir.held).unwrap_or_else(|_| json!([]));
    }

    root
}

/// Same document as [`serialize`], written field by field from borrowed IR parts.
#[derive(Serialize)]
struct Graph<'a> {
    entities: &'a [Entity],
    #[serde(skip_serializing_if = "<[HeldFact]>::is_empty")]
    held: &'a [HeldFact],
    meta: Meta<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposed_extensions: Option<&'a ProposedExtensions>,
    relations: &'a [Relation],
    schema: SchemaOut<'a>,
}

pub fn to_vec(ir: &OntologyIR) -> Vec<u8> {
    let published = publish(ir);
    let ir = published.as_ref();
    let show_proposed =
        ir.meta.schema_mode == SchemaMode::Hybrid || !ir.proposed_extensions.is_empty();
    let names = store_names(ir);
    let g = Graph {
        entities: &ir.entities,
        held: &ir.held,
        meta: meta(&ir.meta),
        proposed_extensions: show_proposed.then_some(&ir.proposed_extensions),
        relations: &ir.relations,
        schema: schema_out(&ir.schema, &names),
    };
    serde_json::to_vec(&g).unwrap_or_default()
}

/// Consumes `ir` and writes JSON progressively while dropping `entities` and `relations`
/// as soon as each section is serialized, avoiding peak heap coexistence of full IR + JSON.
pub fn to_vec_consuming(ir: OntologyIR) -> Vec<u8> {
    to_vec_consuming_with_lineage(ir, None)
}

/// Like [`to_vec_consuming`], optionally stamping missing per-fact `lineage` on the fly
/// right before each entity/relation is serialized and dropped.
pub fn to_vec_consuming_with_lineage(
    mut ir: OntologyIR,
    lineage: Option<&crate::pipeline::lineage::LineageStamp>,
) -> Vec<u8> {
    strip_implied_names(&mut ir);
    let est = ir.entities.len() * 180 + ir.relations.len() * 160 + 1024;
    let mut out = Vec::with_capacity(est);
    // Names come from the records' properties, so read them before the records go.
    let names = store_names(&ir);
    out.push(b'{');

    out.extend_from_slice(b"\"entities\":[");
    for (i, mut e) in std::mem::take(&mut ir.entities).into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        if e.lineage.is_none() {
            if let Some(stamp) = lineage {
                e.lineage = Some(stamp.build(&e.provenance));
            }
        }
        let _ = serde_json::to_writer(&mut out, &e);
    }
    out.push(b']');

    if !ir.held.is_empty() {
        out.extend_from_slice(b",\"held\":[");
        for (i, h) in std::mem::take(&mut ir.held).into_iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            let _ = serde_json::to_writer(&mut out, &h);
        }
        out.push(b']');
    }

    out.extend_from_slice(b",\"meta\":");
    let _ = serde_json::to_writer(&mut out, &meta(&ir.meta));

    let show_proposed =
        ir.meta.schema_mode == SchemaMode::Hybrid || !ir.proposed_extensions.is_empty();
    if show_proposed {
        out.extend_from_slice(b",\"proposed_extensions\":");
        let _ = serde_json::to_writer(&mut out, &ir.proposed_extensions);
    }

    out.extend_from_slice(b",\"relations\":[");
    for (i, mut r) in std::mem::take(&mut ir.relations).into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        if r.lineage.is_none() {
            if let Some(stamp) = lineage {
                r.lineage = Some(stamp.build(&r.provenance));
            }
        }
        let _ = serde_json::to_writer(&mut out, &r);
    }
    out.push(b']');

    out.extend_from_slice(b",\"schema\":");
    let _ = serde_json::to_writer(&mut out, &schema_out(&ir.schema, &names));

    out.push(b'}');
    out
}

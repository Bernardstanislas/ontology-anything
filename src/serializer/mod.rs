pub mod auto_ontology_mcp;
pub mod graphml;
pub mod json_ld;
pub mod loss_report;
pub mod mermaid;
pub mod neo4j_csv;
pub mod property_graph;
pub mod turtle;

use serde_json::{json, Map, Value};

use crate::ir::OntologyIR;
use crate::schema::OutputFormat;

pub fn serialize_ir(ir: &OntologyIR, format: OutputFormat) -> Value {
    serialize_ir_with(ir, format, None)
}

/// [`serialize_ir`] with the base IRI of JSON-LD and Turtle (`None` =
/// [`json_ld::DEFAULT_BASE_IRI`]). Text formats come back as their [`envelope`].
pub fn serialize_ir_with(ir: &OntologyIR, format: OutputFormat, base_iri: Option<&str>) -> Value {
    serialize_ir_with_options(
        ir,
        format,
        base_iri,
        auto_ontology_mcp::AomSerializeOptions::default(),
    )
}

/// [`serialize_ir_with`] with explicit `auto_ontology_mcp` batch options.
pub fn serialize_ir_with_options(
    ir: &OntologyIR,
    format: OutputFormat,
    base_iri: Option<&str>,
    aom: auto_ontology_mcp::AomSerializeOptions,
) -> Value {
    let base = base_iri.unwrap_or(json_ld::DEFAULT_BASE_IRI);
    match format {
        OutputFormat::PropertyGraph => property_graph::serialize(ir),
        OutputFormat::JsonLd => json_ld::serialize_with_base(ir, base),
        OutputFormat::AutoOntologyMcp => auto_ontology_mcp::serialize_with_options(ir, aom),
        OutputFormat::Turtle => envelope(ir, format, json!(turtle::serialize(ir, base))),
        OutputFormat::GraphMl => envelope(ir, format, json!(graphml::serialize(ir))),
        OutputFormat::Mermaid => envelope(ir, format, json!(mermaid::serialize(ir))),
        OutputFormat::Neo4jCsv => {
            let f = neo4j_csv::serialize(ir);
            let mut files = Map::new();
            files.insert(neo4j_csv::NODES_FILE.into(), json!(f.nodes));
            files.insert(neo4j_csv::RELATIONSHIPS_FILE.into(), json!(f.relationships));
            files.insert(neo4j_csv::META_FILE.into(), json!(f.meta));
            envelope(ir, format, Value::Object(files))
        }
    }
}

/// The JSON envelope that carries a text format through the cache, jobs, HTTP and gRPC:
/// `{"format", "media_type", "meta", "content"}`, or `"files"` (name -> text) for
/// `neo4j_csv`. The CLI writes `content` (or the files) raw; `POST /v1/ontology/extract`
/// answers with `content` and its media type.
pub fn envelope(ir: &OntologyIR, format: OutputFormat, body: Value) -> Value {
    let key = if body.is_object() { "files" } else { "content" };
    tracing::debug!(
        format = format.as_str(),
        entities = ir.entities.len(),
        relations = ir.relations.len(),
        "text format serialized"
    );
    let mut m = Map::new();
    m.insert("format".into(), json!(format.as_str()));
    m.insert("media_type".into(), json!(format.media_type()));
    m.insert("meta".into(), json!(ir.meta));
    m.insert(key.into(), body);
    Value::Object(m)
}

/// A text format's envelope from the engine: its format name and single content.
pub fn envelope_content(v: &Value) -> Option<(&str, &str)> {
    let format = v.get("format")?.as_str()?;
    let content = v.get("content")?.as_str()?;
    Some((format, content))
}

/// The run's meta as `(key, value)` pairs for formats that state it inline. `cache_hit`
/// is left out: a cached copy of the text would otherwise claim the wrong value.
pub(crate) fn meta_pairs(ir: &OntologyIR) -> Vec<(String, Value)> {
    match serde_json::to_value(&ir.meta) {
        Ok(Value::Object(m)) => m
            .into_iter()
            .filter(|(k, v)| k != "cache_hit" && !v.is_null())
            .collect(),
        _ => Vec::new(),
    }
}

/// A JSON value as one line of text: strings as is, anything else as JSON.
pub(crate) fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Serializes straight to JSON bytes. The property graph is written from the IR without
/// building an intermediate `Value` tree, which would cost several times the output size.
pub fn serialize_ir_bytes(ir: &OntologyIR, format: OutputFormat) -> Vec<u8> {
    match format {
        OutputFormat::PropertyGraph => property_graph::to_vec(ir),
        other => serde_json::to_vec(&serialize_ir(ir, other)).unwrap_or_default(),
    }
}

/// Consuming variant of [`serialize_ir_bytes`] that drops `entities` and `relations`
/// progressively as they are serialized to minimize peak heap usage.
pub fn serialize_ir_bytes_consuming(ir: OntologyIR, format: OutputFormat) -> Vec<u8> {
    serialize_ir_bytes_consuming_with(ir, format, None)
}

/// [`serialize_ir_bytes_consuming`] with the JSON-LD base IRI.
pub fn serialize_ir_bytes_consuming_with(
    ir: OntologyIR,
    format: OutputFormat,
    base_iri: Option<&str>,
) -> Vec<u8> {
    serialize_ir_bytes_consuming_with_options(
        ir,
        format,
        base_iri,
        auto_ontology_mcp::AomSerializeOptions::default(),
    )
}

/// [`serialize_ir_bytes_consuming_with`] with explicit `auto_ontology_mcp` batch options.
pub fn serialize_ir_bytes_consuming_with_options(
    ir: OntologyIR,
    format: OutputFormat,
    base_iri: Option<&str>,
    aom: auto_ontology_mcp::AomSerializeOptions,
) -> Vec<u8> {
    match format {
        OutputFormat::PropertyGraph => property_graph::to_vec_consuming(ir),
        other => serde_json::to_vec(&serialize_ir_with_options(&ir, other, base_iri, aom))
            .unwrap_or_default(),
    }
}

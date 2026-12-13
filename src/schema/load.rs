//! One schema loader for the CLI (`--schema`), HTTP and gRPC (`ontology_schema` given as
//! text or as a JSON value). The format is told from the content; the file extension
//! only settles what the content leaves open. Every reader returns the same
//! [`OntologySchema`] plus one warning per kind of rule it could not hold.

use serde_json::Value;

use super::{aom, jsonld, jsonschema, owl, rdfxml, sql, turtle, xml, OntologySchema};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaFormat {
    /// This engine's own schema, in JSON.
    Json,
    /// This engine's own schema, in YAML.
    Yaml,
    AomExport,
    Turtle,
    NTriples,
    RdfXml,
    JsonLd,
    OwlXml,
    OwlFunctional,
    Manchester,
    SqlDdl,
    JsonSchema,
}

impl SchemaFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Yaml => "yaml",
            Self::AomExport => "auto-ontology-mcp export",
            Self::Turtle => "turtle",
            Self::NTriples => "n-triples",
            Self::RdfXml => "rdf/xml",
            Self::JsonLd => "json-ld",
            Self::OwlXml => "owl/xml",
            Self::OwlFunctional => "owl functional syntax",
            Self::Manchester => "manchester owl syntax",
            Self::SqlDdl => "sql ddl",
            Self::JsonSchema => "json schema",
        }
    }
}

/// What a schema file can be, for error messages and `--help`.
pub const FORMATS_HELP: &str = "this engine's schema (JSON or YAML), an auto-ontology-mcp export, \
Turtle, N-Triples, RDF/XML, JSON-LD, OWL/XML, OWL Functional Syntax, Manchester OWL Syntax, \
SQL DDL or JSON Schema";

const MANCHESTER_FRAMES: &[&str] = &[
    "Prefix:",
    "Ontology:",
    "Class:",
    "ObjectProperty:",
    "DataProperty:",
    "AnnotationProperty:",
    "Individual:",
    "Datatype:",
    "DisjointClasses:",
    "EquivalentClasses:",
];

/// The first line that is not blank and not a `#` comment.
fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("")
}

fn looks_like_ntriples(line: &str) -> bool {
    if line.starts_with("_:") {
        return true;
    }
    let Some(rest) = line.strip_prefix('<') else {
        return false;
    };
    let Some(end) = rest.find('>') else {
        return false;
    };
    let iri = &rest[..end];
    !iri.is_empty()
        && !iri.contains(char::is_whitespace)
        && iri.contains(':')
        && rest[end + 1..].trim_start().starts_with(['<', '_'])
}

/// The JSON-shaped formats, told apart by their keys.
/// `yaml` names the format of this engine's own schema when no other shape matches.
pub fn value_format(v: &Value, yaml: bool) -> SchemaFormat {
    if jsonld::looks_like_jsonld(v) {
        SchemaFormat::JsonLd
    } else if aom::looks_like_aom_schema(v) {
        SchemaFormat::AomExport
    } else if jsonschema::looks_like_json_schema(v) {
        SchemaFormat::JsonSchema
    } else if yaml {
        SchemaFormat::Yaml
    } else {
        SchemaFormat::Json
    }
}

/// The format of schema text `raw`; `ext` (lowercase, no dot, may be empty) is used only
/// when the content does not decide.
pub fn detect(raw: &str, ext: &str) -> SchemaFormat {
    let t = raw.trim_start_matches('\u{feff}').trim_start();
    let line = first_line(t);
    if t.starts_with('{') || t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            return value_format(&v, false);
        }
    }
    if looks_like_ntriples(line) {
        return SchemaFormat::NTriples;
    }
    if t.starts_with('<') {
        if let Some(root) = xml::root_name(t) {
            let local = root.rsplit(':').next().unwrap_or(&root);
            if local == "RDF" || (local != "Ontology" && t.contains(turtle::RDF)) {
                return SchemaFormat::RdfXml;
            }
            if local == "Ontology" {
                // `<Ontology xmlns="…owl#">` and `<owl:Ontology xmlns:owl="…owl#">` are OWL/XML;
                // `<owl:Ontology>` with the RDF namespace is RDF/XML.
                return if root.contains(':') && t.contains(turtle::RDF) {
                    SchemaFormat::RdfXml
                } else {
                    SchemaFormat::OwlXml
                };
            }
            return if ext == "owx" {
                SchemaFormat::OwlXml
            } else {
                SchemaFormat::RdfXml
            };
        }
    }
    if turtle::looks_like_turtle(t) {
        return SchemaFormat::Turtle;
    }
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.starts_with("Prefix(") || compact.starts_with("Ontology(") {
        return SchemaFormat::OwlFunctional;
    }
    if line
        .split_whitespace()
        .next()
        .is_some_and(|w| MANCHESTER_FRAMES.contains(&w))
    {
        return SchemaFormat::Manchester;
    }
    if sql::looks_like_sql(t) {
        return SchemaFormat::SqlDdl;
    }
    match ext {
        "ttl" | "turtle" | "n3" | "owl" => SchemaFormat::Turtle,
        "nt" => SchemaFormat::NTriples,
        "rdf" | "xml" => SchemaFormat::RdfXml,
        "owx" => SchemaFormat::OwlXml,
        "ofn" => SchemaFormat::OwlFunctional,
        "omn" => SchemaFormat::Manchester,
        "sql" | "ddl" => SchemaFormat::SqlDdl,
        "jsonld" => SchemaFormat::JsonLd,
        "json" => SchemaFormat::Json,
        _ => match serde_yaml::from_str::<Value>(t) {
            Ok(v) if v.is_object() => value_format(&v, true),
            _ => SchemaFormat::Yaml,
        },
    }
}

/// Reads schema text in any supported format. Returns the schema (inheritance not yet
/// expanded), the rules it could not hold, and the format it was read as.
pub fn schema_from_text(
    raw: &str,
    ext: &str,
) -> Result<(OntologySchema, Vec<String>, SchemaFormat), String> {
    let format = detect(raw, ext);
    let raw = raw.trim_start_matches('\u{feff}');
    let (schema, warnings) = match format {
        SchemaFormat::Turtle | SchemaFormat::NTriples => {
            let triples = turtle::parse_terms(raw).map_err(|e| {
                let name = if format == SchemaFormat::Turtle {
                    "Turtle"
                } else {
                    "N-Triples"
                };
                format!("{name}: {e}")
            })?;
            let name = if format == SchemaFormat::Turtle {
                "Turtle"
            } else {
                "N-Triples"
            };
            turtle::schema_from_triples(triples, name)?
        }
        SchemaFormat::RdfXml => {
            let triples = rdfxml::parse_terms(raw).map_err(|e| format!("RDF/XML: {e}"))?;
            turtle::schema_from_triples(triples, "RDF/XML")?
        }
        SchemaFormat::OwlXml | SchemaFormat::OwlFunctional | SchemaFormat::Manchester => {
            let (axioms, mut unread, name) = match format {
                SchemaFormat::OwlXml => (
                    owl::parse_owl_xml(raw).map_err(|e| format!("OWL/XML: {e}"))?,
                    Vec::new(),
                    "OWL/XML",
                ),
                SchemaFormat::OwlFunctional => (
                    owl::parse_functional(raw)
                        .map_err(|e| format!("OWL Functional Syntax: {e}"))?,
                    Vec::new(),
                    "OWL Functional Syntax",
                ),
                _ => {
                    let (a, u) = owl::parse_manchester(raw)
                        .map_err(|e| format!("Manchester OWL Syntax: {e}"))?;
                    (a, u, "Manchester OWL Syntax")
                }
            };
            let (triples, mut w) = owl::axioms_to_triples(&axioms, name);
            let (schema, rdf_w) = turtle::schema_from_triples(triples, name)?;
            // Manchester sections with no axiom form, by kind and count.
            unread.sort();
            let mut kinds: Vec<(String, usize)> = Vec::new();
            for u in unread {
                match kinds.iter_mut().find(|(k, _)| *k == u) {
                    Some((_, n)) => *n += 1,
                    None => kinds.push((u, 1)),
                }
            }
            w.extend(
                kinds
                    .into_iter()
                    .map(|(k, n)| format!("{name} schema: {k} not read ({n})")),
            );
            w.extend(rdf_w);
            (schema, w)
        }
        SchemaFormat::SqlDdl => {
            sql::schema_from_sql_with_warnings(raw).map_err(|e| format!("SQL DDL: {e}"))?
        }
        SchemaFormat::Json
        | SchemaFormat::Yaml
        | SchemaFormat::AomExport
        | SchemaFormat::JsonLd
        | SchemaFormat::JsonSchema => {
            let value: Value = if format == SchemaFormat::Yaml || ext == "yaml" || ext == "yml" {
                serde_yaml::from_str(raw)
                    .map_err(|e| format!("{e} (a schema file is {FORMATS_HELP})"))?
            } else {
                serde_json::from_str(raw)
                    .map_err(|e| format!("{e} (a schema file is {FORMATS_HELP})"))?
            };
            if !value.is_object() && !value.is_array() {
                return Err(format!("not a schema (a schema file is {FORMATS_HELP})"));
            }
            let (schema, w, _) = schema_from_value(&value, format == SchemaFormat::Yaml)?;
            return Ok((
                schema,
                w,
                value_format(&value, format == SchemaFormat::Yaml),
            ));
        }
    };
    Ok((schema, warnings, format))
}

/// Reads a schema given as a JSON value: this engine's schema, an auto-ontology-mcp
/// export, JSON-LD, a JSON Schema, or a string holding schema text in any format.
pub fn schema_from_value(
    v: &Value,
    yaml: bool,
) -> Result<(OntologySchema, Vec<String>, SchemaFormat), String> {
    if let Value::String(text) = v {
        return schema_from_text(text, "");
    }
    let format = value_format(v, yaml);
    let (schema, warnings) = match format {
        SchemaFormat::JsonLd => {
            let triples = jsonld::parse_terms(v).map_err(|e| format!("JSON-LD: {e}"))?;
            turtle::schema_from_triples(triples, "JSON-LD")?
        }
        SchemaFormat::AomExport => aom::schema_from_aom_with_warnings(v)
            .map_err(|e| format!("auto-ontology-mcp export: {e}"))?,
        SchemaFormat::JsonSchema => jsonschema::schema_from_json_schema_with_warnings(v)
            .map_err(|e| format!("JSON Schema: {e}"))?,
        _ => {
            super::check_schema_keys(v)?;
            (
                serde_json::from_value(v.clone()).map_err(|e| e.to_string())?,
                Vec::new(),
            )
        }
    };
    Ok((schema, warnings, format))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_by_content_before_extension() {
        let rdf = r##"<?xml version="1.0"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"/>"##;
        assert_eq!(detect(rdf, "owl"), SchemaFormat::RdfXml);
        assert_eq!(detect("@prefix : <x#> .", "owl"), SchemaFormat::Turtle);
        assert_eq!(
            detect("<http://a#x> <http://a#y> <http://a#z> .", "txt"),
            SchemaFormat::NTriples
        );
        assert_eq!(
            detect(
                "<Ontology xmlns=\"http://www.w3.org/2002/07/owl#\"/>",
                "xml"
            ),
            SchemaFormat::OwlXml
        );
        assert_eq!(
            detect("Prefix(:=<http://a#>)", ""),
            SchemaFormat::OwlFunctional
        );
        assert_eq!(
            detect("Prefix: : <http://a#>", ""),
            SchemaFormat::Manchester
        );
        assert_eq!(detect("CREATE TABLE t (id INT);", ""), SchemaFormat::SqlDdl);
        assert_eq!(
            detect(r##"{"$defs": {"A": {"type": "object"}}}"##, ""),
            SchemaFormat::JsonSchema
        );
        assert_eq!(detect(r##"{"@context": {}}"##, ""), SchemaFormat::JsonLd);
        assert_eq!(detect(r##"{"entity_types": []}"##, ""), SchemaFormat::Json);
        assert_eq!(detect("entity_types: []", "yaml"), SchemaFormat::Yaml);
    }
}

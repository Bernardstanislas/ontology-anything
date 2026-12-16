//! Nested JSON, YAML, TOML and XML documents become an ontology without a model: every
//! object is an entity, nested objects are `HAS_<KEY>` relations, values that name
//! another object are references, and every fact carries char offsets, a line and a path
//! (JSON Pointer or XML element path). Arrays inside rows are kept, not dropped. Depth,
//! node and YAML alias limits end with a warning, not a crash. Offline, no API key.
#![cfg(feature = "documents")]

use std::process::Command;
use std::sync::Arc;

use serde_json::Value;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::ir::OntologyIR;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OntologySchema, OutputFormat, SchemaMode};
use ontology_engine::serializer::loss_report::serialize_with_loss_report;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/nested");

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{DIR}/{name}")).unwrap()
}

fn engine() -> Arc<OntologyEngine> {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    engine
}

async fn extract(data: &str, name: &str, schema: Option<(&str, SchemaMode)>) -> Value {
    let ct = ontology_engine::cli::content_type_for(std::path::Path::new(name));
    let (ontology_schema, schema_mode) = match schema {
        Some((file, mode)) => (
            Some(
                ontology_engine::cli::load_schema_with_warnings(std::path::Path::new(&format!(
                    "{DIR}/{file}"
                )))
                .unwrap()
                .0,
            ),
            mode,
        ),
        None => (None, SchemaMode::Auto),
    };
    let options = ExtractionOptions {
        schema_mode,
        output_format: OutputFormat::PropertyGraph,
        ontology_schema,
        ..Default::default()
    };
    engine()
        .extract_sync(
            data.as_bytes(),
            name.to_string(),
            ct.map(str::to_string),
            options,
        )
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

async fn offline(name: &str) -> (Value, String) {
    let text = fixture(name);
    (extract(&text, name, None).await, text)
}

fn entities(doc: &Value) -> &Vec<Value> {
    doc["entities"].as_array().unwrap()
}

fn relations(doc: &Value) -> &Vec<Value> {
    doc["relations"].as_array().unwrap()
}

fn of_type<'a>(doc: &'a Value, ty: &str) -> Vec<&'a Value> {
    entities(doc).iter().filter(|e| e["type"] == ty).collect()
}

fn names(doc: &Value, ty: &str) -> Vec<String> {
    let mut v: Vec<String> = of_type(doc, ty)
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

fn name_of(doc: &Value, id: &str) -> String {
    entities(doc)
        .iter()
        .find(|e| e["id"] == id)
        .map(|e| e["properties"]["name"].as_str().unwrap().to_string())
        .unwrap_or_else(|| panic!("no entity {id}"))
}

/// `(type, source name, target name)` of every relation, sorted.
fn links(doc: &Value) -> Vec<(String, String, String)> {
    let mut v: Vec<(String, String, String)> = relations(doc)
        .iter()
        .map(|r| {
            (
                r["type"].as_str().unwrap().to_string(),
                name_of(doc, r["source_id"].as_str().unwrap()),
                name_of(doc, r["target_id"].as_str().unwrap()),
            )
        })
        .collect();
    v.sort();
    v
}

fn link(ty: &str, s: &str, t: &str) -> (String, String, String) {
    (ty.to_string(), s.to_string(), t.to_string())
}

fn pointers(doc: &Value) -> Vec<String> {
    entities(doc)
        .iter()
        .chain(relations(doc))
        .flat_map(|f| f["provenance"].as_array().unwrap())
        .filter_map(|p| p["pointer"].as_str().map(str::to_string))
        .collect()
}

fn prop_type(doc: &Value, ty: &str, prop: &str) -> String {
    doc["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == ty)
        .and_then(|t| t["properties"][prop]["type"].as_str())
        .unwrap_or_else(|| panic!("no {ty}.{prop} in the schema"))
        .to_string()
}

/// Every provenance of every fact quotes exactly the chars it points at, on the line it
/// names, with a path.
fn assert_grounded(doc: &Value, text: &str) {
    let chars: Vec<char> = text.chars().collect();
    let mut n = 0usize;
    for f in entities(doc).iter().chain(relations(doc)) {
        for p in f["provenance"].as_array().unwrap() {
            let s = p["char_start"].as_u64().unwrap() as usize;
            let e = p["char_end"].as_u64().unwrap() as usize;
            let slice: String = chars[s..e].iter().collect();
            assert_eq!(p["evidence"].as_str(), Some(slice.as_str()), "{f}");
            let line = chars[..s].iter().filter(|c| **c == '\n').count() + 1;
            assert_eq!(p["line"].as_u64(), Some(line as u64), "{p}");
            assert!(
                p["pointer"].as_str().is_some_and(|x| x.starts_with('/')),
                "{p}"
            );
            assert_eq!(p["verified"], true);
            n += 1;
        }
    }
    assert!(n > 0);
}

fn no_warnings(doc: &Value) {
    let w = &doc["meta"]["warnings"];
    assert!(
        w.is_null() || w.as_array().is_some_and(|a| a.is_empty()),
        "{w}"
    );
}

#[tokio::test]
async fn nested_json_root_object_becomes_typed_entities_and_relations() {
    let (doc, text) = offline("company.json").await;
    assert_eq!(names(&doc, "Company"), ["Acme"]);
    assert_eq!(names(&doc, "Department"), ["Engineering", "Sales"]);
    assert_eq!(names(&doc, "Employee"), ["Alice", "Bob", "Carol"]);
    assert_eq!(of_type(&doc, "Headquarter").len(), 1);
    let l = links(&doc);
    for want in [
        link("HAS_DEPARTMENT", "Acme", "Engineering"),
        link("HAS_DEPARTMENT", "Acme", "Sales"),
        link("HAS_EMPLOYEE", "Engineering", "Alice"),
        link("HAS_EMPLOYEE", "Engineering", "Bob"),
        link("HAS_EMPLOYEE", "Sales", "Carol"),
        link("MANAGER", "Bob", "Alice"),
        link("MANAGER", "Carol", "Alice"),
    ] {
        assert!(l.contains(&want), "{want:?} missing from {l:?}");
    }
    assert!(!l.iter().any(|(t, s, _)| t == "MANAGER" && s == "Alice"));
    assert_eq!(prop_type(&doc, "Company", "founded"), "integer");
    assert_eq!(prop_type(&doc, "Company", "public"), "boolean");
    assert_eq!(prop_type(&doc, "Department", "budget"), "number");
    assert_eq!(prop_type(&doc, "Headquarter", "opened"), "date");
    let ptrs = pointers(&doc);
    for want in [
        "/company",
        "/company/departments/0/employees/1",
        "/company/departments/0/employees/1/manager",
        "/company/departments/1/budget",
        "/company/headquarters/city",
    ] {
        assert!(ptrs.iter().any(|p| p == want), "{want} missing");
    }
    assert_eq!(doc["meta"]["ai_calls"], 0);
    assert_grounded(&doc, &text);
    no_warnings(&doc);
}

#[tokio::test]
async fn nested_yaml_services_map_and_depends_on_references() {
    let (doc, text) = offline("compose.yaml").await;
    assert_eq!(names(&doc, "Service"), ["api", "cache", "db", "worker"]);
    assert_eq!(names(&doc, "Volume"), ["pgdata"]);
    let l = links(&doc);
    for want in [
        link("DEPENDS_ON", "api", "db"),
        link("DEPENDS_ON", "api", "cache"),
        link("DEPENDS_ON", "worker", "db"),
        link("HAS_SERVICE", "compose.yaml", "api"),
        link("HAS_VOLUME", "compose.yaml", "pgdata"),
    ] {
        assert!(l.contains(&want), "{want:?} missing from {l:?}");
    }
    let api = of_type(&doc, "Service")
        .into_iter()
        .find(|e| e["properties"]["name"] == "api")
        .unwrap();
    assert_eq!(api["properties"]["ports"], serde_json::json!(["8080:80"]));
    assert_eq!(api["properties"]["image"], "acme/api:1.4");
    assert_eq!(prop_type(&doc, "Service", "ports"), "array");
    assert!(pointers(&doc).contains(&"/services/api/depends_on/1".to_string()));
    assert_grounded(&doc, &text);
    no_warnings(&doc);
}

#[tokio::test]
async fn nested_toml_tables_and_array_of_tables() {
    let (doc, text) = offline("app.toml").await;
    assert_eq!(names(&doc, "App"), ["Acme app"]);
    assert_eq!(names(&doc, "Owner"), ["Alice"]);
    assert_eq!(names(&doc, "Server"), ["alpha", "beta"]);
    assert_eq!(of_type(&doc, "Database").len(), 1);
    assert_eq!(prop_type(&doc, "Database", "max_connections"), "integer");
    assert_eq!(prop_type(&doc, "Database", "enabled"), "boolean");
    assert_eq!(prop_type(&doc, "Owner", "since"), "date");
    let l = links(&doc);
    assert!(l.contains(&link("HAS_SERVER", "Acme app", "beta")), "{l:?}");
    assert!(l.contains(&link("HAS_OWNER", "Acme app", "Alice")), "{l:?}");
    assert!(pointers(&doc).contains(&"/servers/1/ip".to_string()));
    assert_grounded(&doc, &text);
    no_warnings(&doc);
}

#[tokio::test]
async fn nested_xml_elements_attributes_and_id_references() {
    let (doc, text) = offline("company.xml").await;
    assert_eq!(names(&doc, "Company"), ["Acme & Sons"]);
    assert_eq!(
        names(&doc, "Department"),
        ["Research & Development", "Sales"]
    );
    assert_eq!(names(&doc, "Employee"), ["Alice", "Bob", "Carol"]);
    let l = links(&doc);
    for want in [
        link("HAS_DEPARTMENT", "Acme & Sons", "Sales"),
        link("HAS_EMPLOYEE", "Research & Development", "Bob"),
        link("MANAGER", "Bob", "Alice"),
        link("MANAGER", "Carol", "Alice"),
    ] {
        assert!(l.contains(&want), "{want:?} missing from {l:?}");
    }
    let ptrs = pointers(&doc);
    for want in [
        "/company/departments/department[1]/employee[2]",
        "/company/departments/department[1]/employee[2]/@manager",
        "/company/departments/department[2]/employee/role",
    ] {
        assert!(
            ptrs.iter().any(|p| p == want),
            "{want} missing from {ptrs:?}"
        );
    }
    // The quote is the source as written; the name is the text it stands for.
    let rnd = of_type(&doc, "Department")
        .into_iter()
        .find(|e| e["properties"]["name"] == "Research & Development")
        .unwrap();
    assert_eq!(
        rnd["provenance"][0]["evidence"],
        "Research &amp; Development"
    );
    assert_grounded(&doc, &text);
    no_warnings(&doc);
}

#[tokio::test]
async fn nested_arrays_in_rows_become_children_and_multi_valued_properties() {
    let (doc, text) = offline("members.json").await;
    assert_eq!(names(&doc, "Member"), ["Alice", "Bob"]);
    assert_eq!(names(&doc, "Project"), ["Engine", "Portal"]);
    // `rust` repeats across members, so skills are entities of their own.
    assert_eq!(names(&doc, "Skill"), ["go", "python", "rust"]);
    let l = links(&doc);
    for want in [
        link("HAS_PROJECT", "Alice", "Engine"),
        link("HAS_SKILL", "Alice", "rust"),
        link("HAS_SKILL", "Bob", "rust"),
    ] {
        assert!(l.contains(&want), "{want:?} missing from {l:?}");
    }
    let alice = of_type(&doc, "Member")
        .into_iter()
        .find(|e| e["properties"]["name"] == "Alice")
        .unwrap();
    assert_eq!(
        alice["properties"]["skills"],
        serde_json::json!(["rust", "go"])
    );
    assert_eq!(prop_type(&doc, "Project", "year"), "integer");
    assert_grounded(&doc, &text);
    no_warnings(&doc);
}

#[tokio::test]
async fn nested_arrays_in_jsonl_rows_become_child_entities() {
    let (doc, text) = offline("orders.jsonl").await;
    assert_eq!(names(&doc, "Order"), ["Order 1", "Order 2"]);
    // Two `A1` lines with different quantities stay two items.
    assert_eq!(names(&doc, "Item"), ["A1", "A1", "B2"]);
    let l = links(&doc);
    assert!(l.contains(&link("HAS_ITEM", "Order 1", "B2")), "{l:?}");
    assert!(l.contains(&link("HAS_ITEM", "Order 2", "A1")), "{l:?}");
    assert!(pointers(&doc).contains(&"/0/items/1/qty".to_string()));
    assert_grounded(&doc, &text);
    no_warnings(&doc);
}

#[test]
fn nested_arrays_the_table_path_cannot_hold_are_counted_without_values() {
    use ontology_engine::pipeline::grounded_v2::structured::table_warning;
    let w = table_warning(&fixture("members.json"), "application/json").unwrap();
    assert!(
        w.contains("`projects` 2") && w.contains("`skills` 2"),
        "{w}"
    );
    assert!(
        !w.contains("rust") && !w.contains("Engine"),
        "a cell value leaked: {w}"
    );
    let w = table_warning(&fixture("orders.jsonl"), "application/x-ndjson").unwrap();
    assert!(w.contains("`items` 2"), "{w}");
    // A flat table has nothing to count.
    assert!(table_warning("[{\"a\": 1, \"b\": 2}]", "application/json").is_none());
}

#[tokio::test]
async fn nested_arrays_inside_arrays_are_counted_and_mark_the_result_partial() {
    let text = r#"{"grid": {"name": "g", "cells": [[1, 2], [3]]}}"#;
    let doc = extract(text, "grid.json", None).await;
    assert_eq!(names(&doc, "Grid"), ["g"]);
    let w = doc["meta"]["warnings"].to_string();
    assert!(w.contains("3 values in arrays nested in arrays"), "{w}");
    assert!(w.contains("/grid/cells/*"), "{w}");
    assert_eq!(doc["meta"]["partial"], true);
}

#[tokio::test]
async fn strict_schema_holds_unknown_types_with_a_reason() {
    let text = fixture("company.json");
    let doc = extract(
        &text,
        "company.json",
        Some(("company.schema.yaml", SchemaMode::Strict)),
    )
    .await;
    assert_eq!(names(&doc, "Employee"), ["Alice", "Bob", "Carol"]);
    assert!(of_type(&doc, "Company").is_empty());
    let held = doc["held"].as_array().unwrap();
    let company = held
        .iter()
        .find(|h| h["type"] == "Company" && h["kind"] == "entity")
        .expect("Company held");
    assert_eq!(company["reason"], "type_conflict");
    assert_eq!(company["provenance"]["pointer"], "/company");
    assert!(held
        .iter()
        .any(|h| h["type"] == "HAS_DEPARTMENT" && h["kind"] == "relation"));
    let l = links(&doc);
    assert!(l.contains(&link("MANAGER", "Bob", "Alice")), "{l:?}");
    assert!(l.contains(&link("HAS_EMPLOYEE", "Sales", "Carol")), "{l:?}");
    assert_eq!(doc["meta"]["ai_calls"], 0);
}

#[tokio::test]
async fn hybrid_schema_proposes_unknown_types() {
    let text = fixture("company.xml");
    let doc = extract(
        &text,
        "company.xml",
        Some(("company.schema.yaml", SchemaMode::Hybrid)),
    )
    .await;
    assert_eq!(names(&doc, "Company"), ["Acme & Sons"]);
    let ext = &doc["proposed_extensions"];
    let types: Vec<&str> = ext["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(types.contains(&"Company"), "{ext}");
    assert!(!types.contains(&"Employee"), "{ext}");
    let rels: Vec<&str> = ext["relation_types"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(rels.contains(&"HAS_DEPARTMENT"), "{ext}");
    assert_eq!(doc["meta"]["ai_calls"], 0);
}

#[tokio::test]
async fn every_output_format_keeps_every_path_locator() {
    use OutputFormat::*;
    for name in [
        "company.json",
        "company.xml",
        "compose.yaml",
        "app.toml",
        "members.json",
    ] {
        let (doc, _) = offline(name).await;
        let ir: OntologyIR = serde_json::from_value(doc).unwrap();
        for format in [
            PropertyGraph,
            JsonLd,
            Turtle,
            Neo4jCsv,
            GraphMl,
            Mermaid,
            AutoOntologyMcp,
        ] {
            let (_, r) = serialize_with_loss_report(&ir, format, None);
            assert!(
                r.provenance_locators.total > 0,
                "{name} {}: no locators counted",
                r.format
            );
            let lost = r.provenance_locators.missing();
            // `auto_ontology_mcp` records carry one `_locator` each by contract; the
            // report counts the rest as a warning, not a loss of the fact's paths.
            if format != AutoOntologyMcp {
                assert_eq!(lost, 0, "{name} {}: {:?}", r.format, r.losses);
            }
        }
    }
}

#[tokio::test]
async fn guards_depth_ten_thousand_json_ends_with_a_warning() {
    let depth = 10_000;
    let text = format!("{}1{}", "{\"a\": ".repeat(depth), "}".repeat(depth));
    let doc = extract(&text, "deep.json", None).await;
    let w = doc["meta"]["warnings"].to_string();
    assert!(w.contains("deeper than 128 levels"), "{w}");
    assert_eq!(doc["meta"]["partial"], true);
    assert!(!entities(&doc).is_empty());
    let deep = "[".repeat(depth) + &"]".repeat(depth);
    let doc = extract(
        &format!("{{\"x\": {{\"name\": \"n\", \"v\": {deep}}}}}"),
        "deep2.json",
        None,
    )
    .await;
    assert!(doc["meta"]["warnings"].to_string().contains("not read"));
}

#[tokio::test]
async fn guards_deep_xml_ends_with_a_warning() {
    let depth = 10_000;
    let text = format!("<r>{}x{}</r>", "<a>".repeat(depth), "</a>".repeat(depth));
    let doc = extract(&text, "deep.xml", None).await;
    let w = doc["meta"]["warnings"].to_string();
    assert!(w.contains("deeper than 128 levels"), "{w}");
}

#[tokio::test]
async fn guards_yaml_alias_bomb_ends_with_a_warning() {
    let mut text = String::from(
        "a: &a [\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\",\"lol\"]\n",
    );
    let letters = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'];
    for w in letters.windows(2) {
        let refs = vec![format!("*{}", w[0]); 9].join(",");
        text.push_str(&format!("{}: &{} [{refs}]\n", w[1], w[1]));
    }
    let started = std::time::Instant::now();
    let doc = extract(&text, "bomb.yaml", None).await;
    let w = doc["meta"]["warnings"].to_string();
    assert!(w.contains("alias"), "{w}");
    assert!(started.elapsed().as_secs() < 30);
}

#[test]
fn guards_offline_gate_accepts_nested_documents() {
    for name in [
        "company.json",
        "compose.yaml",
        "app.toml",
        "company.xml",
        "orders.jsonl",
        "members.json",
    ] {
        assert!(
            ontology_engine::cli::reads_without_model(std::path::Path::new(&format!(
                "{DIR}/{name}"
            ))),
            "{name}"
        );
    }
}

#[test]
fn cli_offline_nested_json_without_a_schema() {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .args(["extract", &format!("{DIR}/company.json"), "--offline"])
        .env_remove("OPENROUTER_API_KEY")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!of_type(&doc, "Employee").is_empty());
    assert!(relations(&doc).iter().any(|r| r["type"] == "HAS_EMPLOYEE"));
}

#[tokio::test]
async fn flat_tables_keep_the_table_path() {
    // A flat JSON array is still read by the table path: no paths, one row type.
    let doc = extract(
        "[{\"name\": \"Ann\", \"team\": \"Core\"}, {\"name\": \"Ben\", \"team\": \"Core\"}]",
        "people.json",
        None,
    )
    .await;
    assert_eq!(of_type(&doc, "Person").len(), 2);
    assert!(pointers(&doc).is_empty());
    let schema: OntologySchema = serde_json::from_value(doc["schema"].clone()).unwrap();
    assert!(schema.entity_types.iter().any(|t| t.name == "Team"));
}

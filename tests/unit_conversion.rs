//! A schema's `unit` is enforced: a number written in another unit of the same dimension
//! is converted to the declared unit (`3 lb` -> 1.36077711 kg, `Weight (g)` 1500 -> 1.5
//! kg, `212 °F` -> 100 °C), and one in a unit of another dimension or currency, or in a
//! unit not known, is held as `schema_violation` with rule `unit`, never stored as if it
//! were in the declared unit. Evidence keeps the value as written. Without a schema, the
//! unit a header, a title or the cells write becomes the induced property's `unit`.
//! Offline: no API key, no network.

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::mock::MockModelProvider;
use ontology_engine::schema::{ExtractionOptions, OntologySchema, SchemaMode};

const PARCEL: &str = "entity_types:
  - name: Parcel
    properties:
      id: {type: string, required: true}
      weight: {type: number, unit: kg}
      length: {type: number, unit: m}
";

fn run(dir: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(dir)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .arg("extract")
        .args(args)
        .arg("--offline")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is JSON")
}

/// Extracts `data` (written as `file`) with the schema `schema` (written as `schema_file`).
fn with_schema(file: &str, data: &str, schema_file: &str, schema: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(file), data).unwrap();
    std::fs::write(dir.path().join(schema_file), schema).unwrap();
    run(dir.path(), &[file, "--schema", schema_file])
}

fn without_schema(file: &str, data: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(file), data).unwrap();
    run(dir.path(), &[file])
}

fn entity<'a>(doc: &'a Value, id: &str) -> &'a Value {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["properties"]["id"] == id || e["properties"]["station"] == id)
        .unwrap_or_else(|| panic!("no entity {id}: {doc:#}"))
}

fn held(doc: &Value) -> Vec<Value> {
    doc["held"].as_array().cloned().unwrap_or_default()
}

fn warnings(doc: &Value) -> Vec<String> {
    doc["meta"]["warnings"]
        .as_array()
        .map(|w| {
            w.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The one held value of `property`, with its rule and what it says.
fn held_value(doc: &Value, property: &str) -> Value {
    let h: Vec<Value> = held(doc)
        .into_iter()
        .filter(|h| h["detail"]["property"] == property)
        .collect();
    assert_eq!(h.len(), 1, "{doc:#}");
    assert_eq!(h[0]["kind"], "property");
    assert_eq!(h[0]["reason"], "schema_violation");
    assert_eq!(h[0]["detail"]["rule"], "unit");
    h[0].clone()
}

fn induced_prop(doc: &Value, prop: &str) -> (String, Option<String>) {
    let p = doc["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|t| t["properties"].get(prop))
        .unwrap_or_else(|| panic!("no induced property {prop}: {:#}", doc["schema"]));
    (
        p["type"].as_str().unwrap().to_string(),
        p["unit"].as_str().map(str::to_string),
    )
}

#[test]
fn header_and_cell_units_convert_to_the_declared_unit() {
    let doc = with_schema(
        "p.csv",
        "id,Weight (g),Length (cm)\nP1,1500,120\nP2,3 lb,2 m\nP3,72 kg,30\n",
        "s.yaml",
        PARCEL,
    );
    let w = |id: &str| entity(&doc, id)["properties"]["weight"].clone();
    let l = |id: &str| entity(&doc, id)["properties"]["length"].clone();
    assert_eq!(
        (w("P1"), w("P2"), w("P3")),
        (json!(1.5), json!(1.36077711), json!(72.0))
    );
    assert_eq!(
        (l("P1"), l("P2"), l("P3")),
        (json!(1.2), json!(2.0), json!(0.3))
    );
    // Evidence keeps the cells as written.
    assert_eq!(
        entity(&doc, "P2")["provenance"][0]["evidence"],
        "P2,3 lb,2 m"
    );
    assert!(held(&doc).is_empty(), "{doc:#}");
    let w = warnings(&doc);
    for line in [
        "Parcel.weight: 1 value(s) converted from g to kg",
        "Parcel.weight: 1 value(s) converted from lb to kg",
        "Parcel.length: 2 value(s) converted from cm to m",
    ] {
        assert!(w.contains(&line.to_string()), "{w:?}");
    }

    let doc = with_schema(
        "q.csv",
        "id,weight,length\nP1,1.5 t,120 cm\nP2,\"3,200 g\",2 m\n",
        "s.yaml",
        PARCEL,
    );
    assert_eq!(entity(&doc, "P1")["properties"]["weight"], json!(1500.0));
    assert_eq!(entity(&doc, "P2")["properties"]["weight"], json!(3.2));
    assert_eq!(entity(&doc, "P1")["properties"]["length"], json!(1.2));
}

#[test]
fn json_values_convert_and_another_dimension_is_held() {
    let doc = with_schema(
        "j.json",
        r#"[{"id":"P1","weight":"3 lb"},{"id":"P2","weight":"500 g"},{"id":"P3","weight":"2 m"}]"#,
        "s.yaml",
        PARCEL,
    );
    assert_eq!(
        entity(&doc, "P1")["properties"]["weight"],
        json!(1.36077711)
    );
    assert_eq!(entity(&doc, "P2")["properties"]["weight"], json!(0.5));
    assert!(entity(&doc, "P3")["properties"].get("weight").is_none());
    let h = held_value(&doc, "weight");
    assert_eq!(h["detail"]["written"], "2 m");
    assert_eq!(h["detail"]["unit"], "m");
    assert_eq!(h["detail"]["expected"], "kg");
    assert_eq!(h["detail"]["value"], "2 m");
    assert!(h["provenance"]["evidence"]
        .as_str()
        .unwrap()
        .contains("2 m"));
    assert!(warnings(&doc)
        .contains(&"Parcel.weight: 1 value(s) in m held (declared unit kg)".to_string()));
}

#[test]
fn a_cell_unit_not_known_is_held_with_what_was_written() {
    let doc = with_schema(
        "u.csv",
        "id,weight\nP1,3 stone\nP2,3 lb\n",
        "s.yaml",
        PARCEL,
    );
    let h = held_value(&doc, "weight");
    assert_eq!(
        [
            &h["detail"]["written"],
            &h["detail"]["unit"],
            &h["detail"]["expected"]
        ],
        [&json!("3 stone"), &json!("stone"), &json!("kg")]
    );
}

#[test]
fn nested_documents_convert_and_hold_the_same_way() {
    let doc = with_schema(
        "nest.json",
        r#"{"shipment":{"carrier":"DHL","parcels":[{"id":"P1","weight":"3 lb"},{"id":"P2","weight":"500 g"},{"id":"P3","weight":"2 m"}]}}"#,
        "s.yaml",
        PARCEL,
    );
    assert_eq!(
        entity(&doc, "P1")["properties"]["weight"],
        json!(1.36077711)
    );
    assert_eq!(entity(&doc, "P2")["properties"]["weight"], json!(0.5));
    assert!(entity(&doc, "P3")["properties"].get("weight").is_none());
    let h = held_value(&doc, "weight");
    assert_eq!(h["detail"]["written"], "2 m");
    assert_eq!(h["detail"]["expected"], "kg");

    for (file, data) in [
        ("n.yaml", "parcels:\n  - id: P1\n    weight: 3 lb\n  - id: P3\n    weight: 2 m\n"),
        (
            "n.xml",
            "<parcels><parcel><id>P1</id><weight>3 lb</weight></parcel><parcel><id>P3</id><weight>2 m</weight></parcel></parcels>",
        ),
    ] {
        let doc = with_schema(file, data, "s.yaml", PARCEL);
        assert_eq!(
            entity(&doc, "P1")["properties"]["weight"],
            json!(1.36077711),
            "{file}"
        );
        assert_eq!(held_value(&doc, "weight")["detail"]["unit"], "m", "{file}");
    }
}

#[test]
fn a_title_unit_converts_the_table() {
    let doc = with_schema(
        "t.csv",
        "소포 무게 (단위: g)\n\nid,carrier,weight\nP1,DHL,1500\nP2,UPS,250\n",
        "s.yaml",
        PARCEL,
    );
    assert_eq!(entity(&doc, "P1")["properties"]["weight"], json!(1.5));
    assert_eq!(entity(&doc, "P2")["properties"]["weight"], json!(0.25));

    let doc = with_schema(
        "t.md",
        "# Parcels\n\n(단위: g)\n\n| id | carrier | weight |\n|---|---|---|\n| P1 | DHL | 1500 |\n",
        "s.yaml",
        PARCEL,
    );
    assert_eq!(entity(&doc, "P1")["properties"]["weight"], json!(1.5));
}

#[test]
fn fahrenheit_converts_to_celsius() {
    let doc = with_schema(
        "w.csv",
        "station,temperature\nS1,212 °F\nS2,-40°F\nS3,98.6 F\nS4,25\n",
        "s.yaml",
        "entity_types:\n  - name: Reading\n    properties:\n      station: {type: string}\n      temperature: {type: number, unit: °C}\n",
    );
    let t = |id: &str| entity(&doc, id)["properties"]["temperature"].clone();
    assert_eq!(
        [t("S1"), t("S2"), t("S3"), t("S4")],
        [json!(100.0), json!(-40.0), json!(37.0), json!(25.0)]
    );
}

#[test]
fn turtle_schemas_declare_units_with_qudt_iris() {
    let ttl = "@prefix ex: <http://example.org/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix qudt: <http://qudt.org/schema/qudt/> .
@prefix unit: <http://qudt.org/vocab/unit/> .
ex:Reading a owl:Class .
ex:station a owl:DatatypeProperty ; rdfs:domain ex:Reading ; rdfs:range xsd:string .
ex:temperature a owl:DatatypeProperty ; rdfs:domain ex:Reading ; rdfs:range xsd:decimal ; qudt:unit unit:DEG_C .
ex:mass a owl:DatatypeProperty ; rdfs:domain ex:Reading ; rdfs:range xsd:decimal ; qudt:hasUnit unit:KiloGM .
";
    let doc = with_schema(
        "r.csv",
        "station,temperature,mass\nS1,212 °F,3 lb\nS2,25,2 m\n",
        "s.ttl",
        ttl,
    );
    // The schema keeps the IRI as written; values are read against it.
    let mass = &doc["schema"]["entity_types"][0]["properties"]["mass"]["unit"];
    assert_eq!(mass, "http://qudt.org/vocab/unit/KiloGM");
    assert_eq!(
        entity(&doc, "S1")["properties"]["temperature"],
        json!(100.0)
    );
    assert_eq!(entity(&doc, "S1")["properties"]["mass"], json!(1.36077711));
    assert_eq!(entity(&doc, "S2")["properties"]["temperature"], json!(25.0));
    let h = held_value(&doc, "mass");
    assert_eq!(
        [
            &h["detail"]["written"],
            &h["detail"]["unit"],
            &h["detail"]["expected"]
        ],
        [&json!("2 m"), &json!("m"), &json!("kg")]
    );
}

#[test]
fn another_currency_is_held_never_converted() {
    let schema = "entity_types:\n  - name: Item\n    properties:\n      sku: {type: string, required: true}\n      price: {type: number, unit: KRW}\n";
    let doc = with_schema(
        "c.csv",
        "sku,price\nA1,\"₩6,000\"\nA2,$5\nA3,\"1,200원\"\n",
        "s.yaml",
        schema,
    );
    let price = |id: &str| {
        doc["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["properties"]["sku"] == id)
            .map(|e| e["properties"]["price"].clone())
            .unwrap()
    };
    assert_eq!(price("A1"), json!(6000.0));
    assert_eq!(price("A3"), json!(1200.0));
    assert_eq!(price("A2"), Value::Null);
    let h = held_value(&doc, "price");
    assert_eq!(
        [
            &h["detail"]["written"],
            &h["detail"]["unit"],
            &h["detail"]["expected"]
        ],
        [&json!("$5"), &json!("USD"), &json!("KRW")]
    );

    // A header that names another currency holds the whole column.
    let doc = with_schema("h.csv", "sku,Price (USD)\nA1,5\n", "s.yaml", schema);
    let h = held_value(&doc, "price");
    assert_eq!(h["detail"]["written"], "5");
    assert_eq!(h["detail"]["unit"], "USD");
}

#[test]
fn a_schema_unit_not_known_is_a_warning_and_converts_nothing() {
    let doc = with_schema(
        "j.json",
        r#"[{"id":"P1","weight":"3 lb"}]"#,
        "s.yaml",
        "entity_types:\n  - name: Parcel\n    properties:\n      id: {type: string, required: true}\n      weight: {type: number, unit: widgets}\n",
    );
    assert!(warnings(&doc).contains(
        &"Parcel.weight: unit \"widgets\" is not a known unit; its values are not converted"
            .to_string()
    ));
    assert_eq!(entity(&doc, "P1")["properties"]["weight"], json!(3.0));
    assert!(held(&doc).is_empty());
}

#[test]
fn induced_schemas_carry_the_unit_of_headers_titles_and_cells() {
    let doc = without_schema(
        "p.csv",
        "id,Weight (g),Length (cm)\nP1,1500,120\nP2,3 lb,2 m\nP3,72 kg,30\n",
    );
    assert_eq!(
        induced_prop(&doc, "weight_g"),
        ("number".into(), Some("g".into()))
    );
    assert_eq!(
        induced_prop(&doc, "length_cm"),
        ("integer".into(), Some("cm".into()))
    );
    let p = |id: &str| entity(&doc, id)["properties"].clone();
    assert_eq!(p("P2")["weight_g"], json!(1360.77711));
    assert_eq!(p("P3")["weight_g"], json!(72000.0));
    assert_eq!(p("P2")["length_cm"], json!(200));

    // Mixed units of one dimension: the unit the column writes most.
    let doc = without_schema("m.csv", "id,cargo,qty\nA,1.5 t,1\nB,300 kg,2\nC,2 t,3\n");
    assert_eq!(
        induced_prop(&doc, "cargo"),
        ("number".into(), Some("t".into()))
    );
    assert_eq!(entity(&doc, "A")["properties"]["cargo"], json!(1.5));
    assert_eq!(entity(&doc, "B")["properties"]["cargo"], json!(0.3));

    // Mixed dimensions: no number, and never the rows' name.
    let doc = without_schema("d.csv", "id,cargo,qty\nA,1.5 t,1\nB,3 m,2\n");
    assert_eq!(induced_prop(&doc, "cargo"), ("string".into(), None));
    assert_eq!(entity(&doc, "B")["properties"]["cargo"], "3 m");

    // A title's unit.
    let doc = without_schema(
        "t.csv",
        "소포 무게 (단위: g)\n\nid,carrier,weight\nP1,DHL,1500\nP2,UPS,250\n",
    );
    assert_eq!(
        induced_prop(&doc, "weight"),
        ("integer".into(), Some("g".into()))
    );

    // A header in Korean.
    let doc = without_schema("k.csv", "id,길이(cm),무게(kg)\nA,10,1.5\nB,20,2\n");
    let units: Vec<Option<String>> = doc["schema"]["entity_types"][0]["properties"]
        .as_object()
        .unwrap()
        .values()
        .map(|p| p["unit"].as_str().map(str::to_string))
        .collect();
    assert!(units.contains(&Some("cm".into())), "{units:?}");
    assert!(units.contains(&Some("kg".into())), "{units:?}");
}

#[tokio::test]
async fn model_extracted_values_follow_the_declared_unit() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    let mock = MockModelProvider::new("units").with_handler(|req, _| {
        if !req.system_prompt.starts_with("SCHEMA_EXTRACTION") {
            return Ok(json!({ "items": [] }).to_string());
        }
        Ok(json!({"entities": [
            {"id": "a", "type": "Parcel", "name": "Parcel Alpha",
             "properties": {"weight": "3 lb"}, "evidence": "Parcel Alpha weighs 3 lb"},
            {"id": "b", "type": "Parcel", "name": "Parcel Beta",
             "properties": {"weight": "2 m"}, "evidence": "Parcel Beta is 2 m long"}
        ], "relations": []})
        .to_string())
    });
    engine.register_provider(Arc::new(mock), true);
    let schema: OntologySchema = serde_yaml::from_str(
        "entity_types:\n  - name: Parcel\n    properties:\n      weight: {type: number, unit: kg}\n",
    )
    .unwrap();
    let doc = engine
        .extract_sync(
            b"Parcel Alpha weighs 3 lb. Parcel Beta is 2 m long.",
            "parcels.txt".into(),
            Some("text/plain".into()),
            ExtractionOptions {
                schema_mode: SchemaMode::Hybrid,
                ontology_schema: Some(schema),
                ..Default::default()
            },
        )
        .await
        .expect("extraction");
    let by_name = |n: &str| {
        doc["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["properties"]["name"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("no {n}: {doc:#}"))
    };
    assert_eq!(
        by_name("Parcel Alpha")["properties"]["weight"],
        json!(1.36077711)
    );
    assert!(by_name("Parcel Beta")["properties"].get("weight").is_none());
    let h = held_value(&doc, "weight");
    assert_eq!(h["detail"]["written"], "2 m");
    assert_eq!(h["detail"]["expected"], "kg");
}

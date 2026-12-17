//! Schema reading from the trilogy sync: lookup tables, OWL individual inequality,
//! strict `name`, and `key_attributes`. Offline, no API key, no network.

use serde_json::Value;
use std::process::{Command, Output};

fn extract(file: &std::path::Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .arg("extract")
        .arg(file)
        .args(extra)
        .output()
        .expect("binary runs")
}

fn run(file: &std::path::Path, extra: &[&str]) -> Value {
    let out = extract(file, extra);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

fn warnings(doc: &Value) -> String {
    doc["meta"]["warnings"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

fn entities(doc: &Value) -> &[Value] {
    doc["entities"].as_array().expect("entities")
}

fn diff_sets(doc: &Value) -> Vec<(String, Vec<String>)> {
    let mut sets: Vec<(String, Vec<String>)> = doc["schema"]["constraints"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter(|c| c["kind"] == "different_from")
        .map(|c| {
            let mut members: Vec<String> = c["params"]["members"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            members.sort();
            (c["target"].as_str().unwrap_or("").to_string(), members)
        })
        .collect();
    sets.sort();
    sets
}

#[test]
fn lookup_tables_are_not_a_table_family() {
    let dir = tempfile::tempdir().unwrap();
    let csv = dir.path().join("one.csv");
    std::fs::write(&csv, "id\n1\n").unwrap();
    let lookup = dir.path().join("lookup.sql");
    let col = "id INT PRIMARY KEY, code TEXT, name TEXT";
    let mut sql = String::new();
    for prefix in ["customer", "product"] {
        for kind in ["type", "status", "category"] {
            sql.push_str(&format!("CREATE TABLE {prefix}_{kind} ({col});\n"));
        }
    }
    sql.push_str(
        "CREATE TABLE customer_orders (id INT PRIMARY KEY, customer_type_id INT REFERENCES customer_type(id), product_type_id INT REFERENCES product_type(id), amount INT);\n",
    );
    std::fs::write(&lookup, sql).unwrap();
    let doc = run(&csv, &["--schema", lookup.to_str().unwrap(), "--offline"]);
    let w = warnings(&doc);
    assert!(
        !w.contains("parallel prefix families") && !w.contains("cross-family foreign key"),
        "{w}"
    );
    assert!(
        !doc["schema"]["entity_types"].as_array().unwrap().is_empty(),
        "{doc}"
    );

    let copies = dir.path().join("copies.sql");
    std::fs::write(
        &copies,
        r#"
CREATE TABLE SEOUL_ROOMS (id INT, tenant_id INT, capacity INT, floor INT);
CREATE TABLE SEOUL_BOOKINGS (id INT, tenant_id INT, room_id INT, guest TEXT);
CREATE TABLE SEOUL_SITES (id INT, tenant_id INT, city TEXT, address TEXT);
CREATE TABLE BUSAN_ROOMS (id INT, tenant_id INT, capacity INT, floor INT);
CREATE TABLE BUSAN_BOOKINGS (id INT, tenant_id INT, room_id INT, guest TEXT);
CREATE TABLE BUSAN_SITES (id INT, tenant_id INT, city TEXT, address TEXT);
"#,
    )
    .unwrap();
    let doc = run(&csv, &["--schema", copies.to_str().unwrap(), "--offline"]);
    let w = warnings(&doc);
    assert!(
        w.contains("parallel prefix families") && w.contains("busan") && w.contains("seoul"),
        "{w}"
    );
}

/// Also the schema of `tests/fixtures/property_graph/different_from.json`.
const PEOPLE: &str = include_str!("fixtures/property_graph/people.ttl");

#[test]
fn different_individuals_are_read_kept_apart_and_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("people.ttl");
    std::fs::write(&schema, PEOPLE).unwrap();
    let csv = dir.path().join("people.csv");
    std::fs::write(&csv, "name\nAlex Chen\nChen\n").unwrap();
    let args = [
        "--schema",
        schema.to_str().unwrap(),
        "--offline",
        "-m",
        "strict",
    ];
    let doc = run(&csv, &args);
    let names: Vec<&str> = entities(&doc)
        .iter()
        .filter_map(|e| e["properties"]["name"].as_str())
        .collect();
    assert_eq!(names.len(), 2, "merged individuals: {doc}");
    assert!(
        names.contains(&"Alex Chen") && names.contains(&"Chen"),
        "{names:?}"
    );
    let sets = diff_sets(&doc);
    assert_eq!(
        sets,
        vec![("Person".into(), vec!["Alex Chen".into(), "Chen".into()])],
        "{doc}"
    );
    let w = warnings(&doc);
    assert!(
        w.contains("differentFrom") && w.contains("not read") && w.contains("Ghost"),
        "{w}"
    );
    assert!(!w.contains("AllDifferent not read"), "{w}");

    let turtle = dir.path().join("out.ttl");
    let jsonld = dir.path().join("out.jsonld");
    let base = [
        "--schema",
        schema.to_str().unwrap(),
        "--offline",
        "-m",
        "strict",
    ];
    for (fmt, path) in [("turtle", &turtle), ("json_ld", &jsonld)] {
        let mut args: Vec<&str> = base.to_vec();
        let out_path = path.to_str().unwrap();
        args.extend(["-f", fmt, "-o", out_path]);
        let out = extract(&csv, &args);
        assert!(
            out.status.success(),
            "{fmt}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let again = run(
            &csv,
            &[
                "--schema",
                path.to_str().unwrap(),
                "--offline",
                "-m",
                "strict",
            ],
        );
        assert_eq!(diff_sets(&again), sets, "{fmt}: {again}");
    }

    let only = dir.path().join("chen.csv");
    std::fs::write(&only, "name\nChen\n").unwrap();
    let known = dir.path().join("known.json");
    std::fs::write(
        &known,
        r#"[{"type":"Person","name":"Alex Chen","aliases":["Chen"]}]"#,
    )
    .unwrap();
    let doc = run(
        &only,
        &[
            "--schema",
            schema.to_str().unwrap(),
            "--offline",
            "-m",
            "strict",
            "--known-entities",
            known.to_str().unwrap(),
        ],
    );
    assert_eq!(entities(&doc).len(), 1, "{doc}");
    assert_eq!(entities(&doc)[0]["properties"]["name"], "Alex Chen");
    let w = warnings(&doc);
    assert!(
        w.contains("declares to be different"),
        "known-entity merge of different individuals: {w}"
    );
}

#[test]
fn strict_output_has_only_declared_properties_and_key_attributes_are_keys() {
    let dir = tempfile::tempdir().unwrap();
    let owl = dir.path().join("account.ttl");
    std::fs::write(
        &owl,
        r#"@prefix : <http://example.org/a#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:Account a owl:Class .
:accountNo a owl:DatatypeProperty ; rdfs:domain :Account ; rdfs:range xsd:integer .
:office a owl:DatatypeProperty ; rdfs:domain :Account ; rdfs:range xsd:string .
:Account owl:hasKey ( :accountNo ) .
"#,
    )
    .unwrap();
    let csv = dir.path().join("accounts.csv");
    std::fs::write(&csv, "account_no,office\n11,Seoul\n").unwrap();
    let doc = run(
        &csv,
        &[
            "--schema",
            owl.to_str().unwrap(),
            "--offline",
            "-m",
            "strict",
            "-f",
            "property_graph",
        ],
    );
    let e = &entities(&doc)[0];
    assert!(e["properties"].get("name").is_none(), "{e}");
    assert_eq!(e["properties"]["account_no"], 11, "{e}");
    let account = doc["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Account")
        .unwrap();
    assert!(account["properties"].get("name").is_none(), "{account}");
    assert!(
        account["auto_ontology_mcp"]["columns"]
            .get("name")
            .is_none(),
        "{account}"
    );

    let hybrid = run(
        &csv,
        &[
            "--schema",
            owl.to_str().unwrap(),
            "--offline",
            "-m",
            "hybrid",
        ],
    );
    assert!(
        entities(&hybrid)[0]["properties"].get("name").is_some(),
        "hybrid keeps the key as name: {hybrid}"
    );

    let parent = dir.path().join("party.ttl");
    std::fs::write(
        &parent,
        r#"@prefix : <http://example.org/a#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:Party a owl:Class .
:name a owl:DatatypeProperty ; rdfs:domain :Party ; rdfs:range xsd:string .
:Account a owl:Class ; rdfs:subClassOf :Party .
:accountNo a owl:DatatypeProperty ; rdfs:domain :Account ; rdfs:range xsd:integer .
:office a owl:DatatypeProperty ; rdfs:domain :Account ; rdfs:range xsd:string .
:Account owl:hasKey ( :accountNo ) .
"#,
    )
    .unwrap();
    let child = run(
        &csv,
        &[
            "--schema",
            parent.to_str().unwrap(),
            "--offline",
            "-m",
            "strict",
        ],
    );
    assert!(
        entities(&child)[0]["properties"].get("name").is_some(),
        "a parent that declares name keeps it: {child}"
    );

    let meta = dir.path().join("meta.json");
    std::fs::write(
        &meta,
        r#"{"entity_types":[{"name":"Account","key_attributes":["accountNo"],"properties":{"accountNo":{"type":"string"}}}]}"#,
    )
    .unwrap();
    let keyed = dir.path().join("keyed.csv");
    std::fs::write(&keyed, "accountNo\n11\n").unwrap();
    let doc = run(
        &keyed,
        &[
            "--schema",
            meta.to_str().unwrap(),
            "--offline",
            "-m",
            "strict",
        ],
    );
    let keys: Vec<&str> = doc["schema"]["entity_types"][0]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(keys, ["accountNo"], "{doc}");
}

/// MOL-83 rules in a meta-ontology `exportOaSchema` document: relation `disjoint_with`
/// (`Rule.disjProp`), a `property_chain` constraint (`Rule.chain`) and an `asymmetric`
/// constraint. They load with no warning through `schema_from_value`,
/// `ExtractionOptions::parse` and CLI `--schema`, stay in the `property_graph` schema, and
/// read back from that output unchanged. A relation stated twice (two endpoint pairs)
/// keeps the `disjoint_with` of both statements.
#[test]
fn meta_ontology_chain_disjoint_and_asymmetric_rules_load_and_round_trip() {
    use ontology_engine::schema::ExtractionOptions;

    let schema = serde_json::json!({
        "name": "meta_ontology_shared_schema",
        "version": "0.1.0",
        "entity_types": [
            {"name": "Agent", "attributes": [{"name": "name", "data_type": "string", "is_key": true}]},
            {"name": "Person", "subclass_of": "Agent", "attributes": [{"name": "name", "data_type": "string", "is_key": true}]},
            {"name": "Robot", "subclass_of": "Agent", "attributes": [{"name": "name", "data_type": "string", "is_key": true}]}
        ],
        "relation_types": [
            {"name": "hasParent", "source": "Person", "target": "Person", "disjoint_with": ["hasChild"]},
            {"name": "hasParent", "source": "Robot", "target": "Robot", "disjoint_with": ["hasSpouse"]},
            {"name": "hasChild", "source": "Person", "target": "Person"},
            {"name": "hasSpouse", "source": "Person", "target": "Person"},
            {"name": "hasBrother", "source": "Person", "target": "Person"},
            {"name": "hasUncle", "source": "Person", "target": "Person"}
        ],
        "constraints": [
            {"kind": "property_chain", "target": "hasUncle", "params": {"chain": ["hasParent", "hasBrother"]}},
            {"kind": "asymmetric", "target": "hasParent"}
        ]
    });
    let (loaded, w, _) = ontology_engine::schema::load::schema_from_value(&schema, false).unwrap();
    assert!(w.is_empty(), "{w:?}");
    loaded.validate().unwrap();
    let parent = loaded
        .relation_types
        .iter()
        .find(|r| r.name == "hasParent")
        .unwrap();
    assert_eq!(parent.disjoint_with, ["hasChild", "hasSpouse"]);
    assert!(loaded.are_relations_disjoint("hasSpouse", "hasParent"));

    let parsed = ExtractionOptions::parse(
        &serde_json::json!({"schema_mode": "strict", "ontology_schema": schema}).to_string(),
    )
    .unwrap();
    assert!(
        parsed.schema_warnings.is_empty(),
        "{:?}",
        parsed.schema_warnings
    );
    parsed.validate().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mol83.json");
    std::fs::write(&file, schema.to_string()).unwrap();
    let csv = dir.path().join("people.csv");
    std::fs::write(&csv, "name\nAda\n").unwrap();
    let args = |s: &std::path::Path| {
        vec![
            "--schema".to_string(),
            s.to_str().unwrap().to_string(),
            "--offline".into(),
            "-m".into(),
            "strict".into(),
        ]
    };
    let a = args(&file);
    let out = extract(&csv, &a.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("not read") && !stderr.contains("schema:"),
        "{stderr}"
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    // No schema warning; the lone `name` column fits Agent, Person and Robot alike, so
    // it is left out and said so.
    assert_eq!(
        warnings(&doc),
        "column \"name\" matches nothing in the schema (it fits Agent.name, Person.name and Robot.name equally, so it was left out)",
    );
    let rels = doc["schema"]["relation_types"].as_array().unwrap();
    let pg_parent = rels.iter().find(|r| r["name"] == "hasParent").unwrap();
    assert_eq!(
        pg_parent["disjoint_with"],
        serde_json::json!(["hasChild", "hasSpouse"])
    );
    // Empty `disjoint_with` is left out, as the contract fixtures pin.
    let child = rels.iter().find(|r| r["name"] == "hasChild").unwrap();
    assert!(child.get("disjoint_with").is_none(), "{child}");
    // An absent `params` is written as `null`.
    assert_eq!(
        doc["schema"]["constraints"],
        serde_json::json!([
            {"kind": "property_chain", "target": "hasUncle", "params": {"chain": ["hasParent", "hasBrother"]}},
            {"kind": "asymmetric", "target": "hasParent", "params": null}
        ])
    );

    let again = dir.path().join("round_trip.json");
    std::fs::write(&again, doc["schema"].to_string()).unwrap();
    let back = run(
        &csv,
        &args(&again).iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(
        warnings(&back),
        warnings(&doc),
        "only the same column warning"
    );
    assert_eq!(
        back["schema"]["relation_types"],
        doc["schema"]["relation_types"]
    );
    assert_eq!(back["schema"]["constraints"], doc["schema"]["constraints"]);
}

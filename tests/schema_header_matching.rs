//! Practical table headers (`Full Name`, `Job Title`, `E-mail`, `이름`, `Start Date`) match a
//! user schema's properties without a model, every fact points at its cells, and a column
//! that matches nothing is named in `meta.warnings` instead of vanishing. Offline: no API
//! key, no network.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

use ontology_engine::schema::load::schema_from_text;

const DIR: &str = "tests/fixtures/header_matching";

fn fixture(name: &str) -> String {
    format!("{DIR}/{name}")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture(name))).unwrap()
}

fn run(args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// `extract <csv> --schema <schema> -m strict --offline -f <format>`.
fn extract(csv: &str, schema: &str, format: &str) -> Vec<u8> {
    run(&[
        "extract",
        &fixture(csv),
        "--schema",
        &fixture(schema),
        "-m",
        "strict",
        "--offline",
        "-f",
        format,
    ])
}

fn graph(csv: &str, schema: &str) -> Value {
    serde_json::from_slice(&extract(csv, schema, "property_graph")).expect("stdout is JSON")
}

fn turtle(csv: &str, schema: &str) -> String {
    String::from_utf8(extract(csv, schema, "turtle")).unwrap()
}

fn of_type<'a>(doc: &'a Value, ty: &str) -> Vec<&'a Value> {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == ty)
        .collect()
}

fn relations<'a>(doc: &'a Value, ty: &str) -> Vec<&'a Value> {
    doc["relations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["type"] == ty)
        .collect()
}

fn warnings(doc: &Value) -> Vec<String> {
    doc["meta"]["warnings"]
        .as_array()
        .map(|w| w.iter().map(|x| x.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

fn person<'a>(doc: &'a Value, name: &str) -> &'a Value {
    of_type(doc, "Person")
        .into_iter()
        .find(|e| e["properties"]["name"] == name)
        .unwrap_or_else(|| panic!("no Person {name}: {doc}"))
}

/// The text a provenance's char range covers.
fn span(text: &str, p: &Value) -> String {
    let s = p["char_start"].as_u64().unwrap() as usize;
    let e = p["char_end"].as_u64().unwrap() as usize;
    text.chars().skip(s).take(e - s).collect()
}

/// Every entity is grounded at its name cell, and every relation's range runs from one
/// end's cell to the other's.
fn assert_cell_provenance(doc: &Value, csv: &str) {
    let text = read(csv);
    let names: std::collections::HashMap<&str, &str> = doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap(),
                e["properties"]["name"].as_str().unwrap(),
            )
        })
        .collect();
    for e in doc["entities"].as_array().unwrap() {
        let p = &e["provenance"][0];
        assert_eq!(p["verified"], true, "{e}");
        assert_eq!(
            span(&text, p),
            e["properties"]["name"].as_str().unwrap(),
            "{e}"
        );
    }
    for r in doc["relations"].as_array().unwrap() {
        let p = &r["provenance"][0];
        let covered = span(&text, p);
        for end in ["source_id", "target_id"] {
            let n = names[r[end].as_str().unwrap()];
            assert!(covered.contains(n), "{csv}: {covered:?} lacks {n}");
        }
        assert!(covered.starts_with(names[r["source_id"].as_str().unwrap()]));
        assert!(covered.ends_with(names[r["target_id"].as_str().unwrap()]));
    }
}

#[test]
fn practical_headers_give_people_companies_and_employment_offline() {
    for (csv, email, started, expected_warnings) in [
        (
            "full_name.csv",
            false,
            true,
            vec!["column \"Salary\" matches nothing in the schema".to_string()],
        ),
        ("employee_name.csv", true, false, vec![]),
        ("korean.csv", true, false, vec![]),
        ("start_date.csv", true, true, vec![]),
    ] {
        let doc = graph(csv, "schema.yaml");
        assert_eq!(of_type(&doc, "Person").len(), 2, "{csv}: {doc}");
        assert_eq!(of_type(&doc, "Company").len(), 2, "{csv}: {doc}");
        assert_eq!(relations(&doc, "EMPLOYED_BY").len(), 2, "{csv}: {doc}");
        assert_eq!(doc["entities"].as_array().unwrap().len(), 4, "{csv}");
        assert_eq!(doc["relations"].as_array().unwrap().len(), 2, "{csv}");
        assert_cell_provenance(&doc, csv);
        assert_eq!(warnings(&doc), expected_warnings, "{csv}");
        assert!(doc
            .get("held")
            .is_none_or(|h| h.as_array().unwrap().is_empty()));
        let first = if csv == "korean.csv" {
            "박민아"
        } else {
            "Mina Park"
        };
        let mina = person(&doc, first);
        assert_eq!(mina["properties"]["title"], "CTO", "{csv}");
        assert_eq!(
            mina["properties"]["email"].as_str(),
            email.then_some("mina@lumen.io"),
            "{csv}"
        );
        assert_eq!(
            mina["properties"]["started"].as_str(),
            started.then_some("2021-03-01"),
            "{csv}"
        );
        // A warning names the column, never its cells.
        assert!(
            warnings(&doc).iter().all(|w| !w.contains("120000")),
            "{csv}"
        );
    }
}

#[test]
fn turtle_carries_the_same_facts_and_warnings() {
    for csv in [
        "full_name.csv",
        "employee_name.csv",
        "korean.csv",
        "start_date.csv",
    ] {
        let ttl = turtle(csv, "schema.yaml");
        let (mina, acme) = if csv == "korean.csv" {
            ("박민아", "에이크미")
        } else {
            ("Mina Park", "Acme Corp")
        };
        for needle in [mina, acme, "CTO"] {
            assert!(
                ttl.contains(&format!("\"{needle}\"")),
                "{csv}: {needle}\n{ttl}"
            );
        }
        // EMPLOYED_BY goes out as its schema.org equivalent, once per row.
        let employed = ttl.matches("<https://schema.org/worksFor> ent:").count();
        assert_eq!(employed, 2, "{csv}\n{ttl}");
        assert_eq!(
            ttl.contains("2021-03-01"),
            matches!(csv, "full_name.csv" | "start_date.csv"),
            "{csv}"
        );
        assert_eq!(
            ttl.contains("column \\\"Salary\\\" matches nothing in the schema"),
            csv == "full_name.csv",
            "{csv}\n{ttl}"
        );
    }
}

#[test]
fn a_header_two_properties_fit_is_left_out_with_a_warning() {
    let doc = graph("two_dates.csv", "two_dates.schema.yaml");
    assert_eq!(of_type(&doc, "Person").len(), 2, "{doc}");
    assert_eq!(relations(&doc, "EMPLOYED_BY").len(), 2, "{doc}");
    for p in of_type(&doc, "Person") {
        let props = p["properties"].as_object().unwrap();
        assert!(!props.contains_key("started"), "{p}");
        assert!(!props.contains_key("left"), "{p}");
    }
    assert_eq!(
        warnings(&doc),
        vec![
            "column \"Date\" matches nothing in the schema (it fits left and started equally, so it was left out)"
        ]
    );
    for p in of_type(&doc, "Person") {
        let keys: Vec<&String> = p["properties"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["name", "title"], "{p}");
    }
    let ttl = turtle("two_dates.csv", "two_dates.schema.yaml");
    assert!(!ttl.contains("\"2021-03-01\"^^xsd:date"), "{ttl}");
    assert!(ttl.contains("column \\\"Date\\\" matches nothing"), "{ttl}");
}

#[test]
fn property_aliases_match_headers_and_survive_every_schema_output() {
    let doc = graph("aliases.csv", "aliases.schema.yaml");
    assert_eq!(of_type(&doc, "Person").len(), 2, "{doc}");
    assert_eq!(of_type(&doc, "Company").len(), 2, "{doc}");
    assert_eq!(relations(&doc, "EMPLOYED_BY").len(), 2, "{doc}");
    assert_cell_provenance(&doc, "aliases.csv");
    assert!(warnings(&doc).is_empty(), "{doc}");
    let mina = person(&doc, "Mina Park");
    assert_eq!(mina["properties"]["title"], "CTO");
    assert_eq!(mina["properties"]["salary"].as_f64(), Some(120000.0));

    // property_graph keeps the aliases as written (`labels` and one text join `aliases`).
    let props = &doc["schema"]["entity_types"][0]["properties"];
    assert_eq!(
        props["salary"]["aliases"],
        serde_json::json!(["Gehalt", "연봉"])
    );
    assert_eq!(props["title"]["aliases"], serde_json::json!(["Rolle"]));
    assert_eq!(props["name"]["aliases"], serde_json::json!(["Mitarbeiter"]));
    assert!(props["name"].get("labels").is_none());

    // Turtle writes them as skos:altLabel and reads them back unchanged.
    let ttl = turtle("aliases.csv", "aliases.schema.yaml");
    assert!(ttl.contains("skos:altLabel \"Gehalt\" , \"연봉\""), "{ttl}");
    let (back, _, _) = schema_from_text(&ttl, "turtle").unwrap();
    let person = back
        .entity_types
        .iter()
        .find(|e| e.name == "Person")
        .unwrap();
    assert_eq!(person.properties["salary"].aliases, ["Gehalt", "연봉"]);
    assert_eq!(person.properties["title"].aliases, ["Rolle"]);
    assert_eq!(person.properties["name"].aliases, ["Mitarbeiter"]);

    // The reread schema matches the same headers.
    let dir = std::env::temp_dir().join(format!("oa-header-aliases-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ttl_path = dir.join("schema.ttl");
    std::fs::write(&ttl_path, &ttl).unwrap();
    let again: Value = serde_json::from_slice(&run(&[
        "extract",
        &fixture("aliases.csv"),
        "--schema",
        ttl_path.to_str().unwrap(),
        "-m",
        "strict",
        "--offline",
    ]))
    .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(person_salary(&again), Some(120000.0));
}

fn person_salary(doc: &Value) -> Option<f64> {
    of_type(doc, "Person")
        .into_iter()
        .find(|e| e["properties"]["name"] == "Mina Park")
        .and_then(|e| e["properties"]["salary"].as_f64())
}

#[test]
fn alias_keys_load_and_a_misspelled_one_is_named() {
    let (s, _, _) = schema_from_text(
        "entity_types:\n  - name: Person\n    properties:\n      email: {type: string, aliases: E-Mail-Adresse, labels: [Courriel, E-Mail-Adresse]}\n",
        "yaml",
    )
    .unwrap();
    assert_eq!(
        s.entity_types[0].properties["email"].aliases,
        ["E-Mail-Adresse", "Courriel"]
    );
    let err = schema_from_text(
        "entity_types:\n  - name: Person\n    properties:\n      email: {type: string, alias: [Mail]}\n",
        "yaml",
    )
    .unwrap_err();
    assert!(err.contains("did you mean 'aliases'?"), "{err}");
    let err = schema_from_text(
        "entity_types:\n  - name: Person\n    properties:\n      email: {type: string, aliases: {a: 1}}\n",
        "yaml",
    )
    .unwrap_err();
    assert!(err.contains("'aliases' must be a list of names"), "{err}");
}

/// Everything but the run's timing.
fn timeless_graph(raw: &[u8]) -> String {
    let s = String::from_utf8(raw.to_vec()).unwrap();
    let key = "\"elapsed_ms\":";
    let Some(at) = s.find(key) else {
        return s;
    };
    let rest = &s[at + key.len()..];
    let digits = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .count();
    let skip = rest.len() - rest.trim_start().len() + digits;
    format!("{}{key} 0{}", &s[..at], &rest[skip..])
}

fn timeless_turtle(raw: &[u8]) -> String {
    String::from_utf8(raw.to_vec())
        .unwrap()
        .lines()
        .filter(|l| !l.contains("oa:elapsed_ms"))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// Headers spelled exactly as the schema's properties give the very output they gave
/// before the header rules existed (pinned from that build).
#[test]
fn exact_headers_give_the_same_bytes_as_before() {
    let pg = extract("exact.csv", "schema.yaml", "property_graph");
    assert_eq!(timeless_graph(&pg), read("exact.property_graph.json"));
    let ttl = extract("exact.csv", "schema.yaml", "turtle");
    assert_eq!(timeless_turtle(&ttl), read("exact.ttl"));
}

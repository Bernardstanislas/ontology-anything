//! No value is lost without a trace: a value the user's schema does not let in (a wrong
//! type, an enum, range or pattern miss, a date the calendar lacks) is held as a
//! `property` fact with the rule it broke, its original value and its row. A missing mark
//! (`N/A`, `-`, blank, `없음`) is no value and is not held. The same key written in NFD
//! (macOS) and NFC is one entity. Offline: no API key, no network.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use tower::ServiceExt;

use ontology_engine::api::{http, OntologyEngine};
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::offline::OfflineProvider;

const DIR: &str = "tests/fixtures/value_rejections";

fn fixture(name: &str) -> String {
    format!("{DIR}/{name}")
}

fn extract(args: &[&str]) -> (Value, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .arg("extract")
        .args(args)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{args:?}: {err}");
    (
        serde_json::from_slice(&out.stdout).expect("stdout is JSON"),
        err,
    )
}

fn strict(csv: &str, schema: &str) -> (Value, String) {
    extract(&[
        &fixture(csv),
        "-s",
        &fixture(schema),
        "-m",
        "strict",
        "--offline",
    ])
}

fn held(v: &Value) -> Vec<Value> {
    v["held"].as_array().cloned().unwrap_or_default()
}

fn entity<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["properties"]["name"] == name)
        .unwrap_or_else(|| panic!("no entity {name}: {v}"))
}

#[test]
fn typed_value_failures_are_held() {
    let (v, _) = strict("typed.csv", "employee.schema.yaml");
    let held = held(&v);
    let rule_of = |prop: &str| -> &Value {
        held.iter()
            .find(|h| h["detail"]["property"] == prop)
            .unwrap_or_else(|| panic!("{prop} not held: {held:#?}"))
    };
    for (prop, value, expected, rule) in [
        ("age", "31.5", "integer", "type"),
        ("score", "-3", "number", "range"),
        ("level", "principal", "string", "enum"),
        ("email", "kim-at-x", "string", "pattern"),
        ("active", "maybe", "boolean", "type"),
        ("revenue", "abc", "number", "type"),
        ("joined", "2024-02-30", "date", "type"),
    ] {
        let h = rule_of(prop);
        assert_eq!(h["kind"], "property", "{h}");
        assert_eq!(h["reason"], "schema_violation", "{h}");
        assert_eq!(h["type"], "Employee", "{h}");
        assert_eq!(h["name"], "Kim", "{h}");
        assert_eq!(h["detail"]["value"], value, "{h}");
        assert_eq!(h["detail"]["expected"], expected, "{h}");
        assert_eq!(h["detail"]["rule"], rule, "{h}");
        let evidence = h["provenance"]["evidence"].as_str().unwrap_or_default();
        assert!(
            evidence.contains(value),
            "{prop}: row evidence {evidence:?}"
        );
        assert!(
            evidence.starts_with("Kim,"),
            "{prop}: row evidence {evidence:?}"
        );
    }
    assert_eq!(
        rule_of("level")["detail"]["allowed"],
        json!(["junior", "senior"])
    );
    assert_eq!(rule_of("score")["detail"]["params"]["min"], 0);
    assert!(rule_of("email")["detail"]["params"]["pattern"].is_string());
    assert_eq!(rule_of("joined")["detail"]["why"], "invalid_date");
    assert_eq!(held.len(), 7, "{held:#?}");

    // Kim is still an entity, without the values that broke the schema.
    assert_eq!(entity(&v, "Kim")["properties"], json!({"name": "Kim"}));
    // Lee's values all fit, so they stay, snapped to the declared spelling.
    assert_eq!(
        entity(&v, "Lee")["properties"],
        json!({"name": "Lee", "age": 40, "score": 88.0, "level": "senior", "email": "lee@x.com",
               "active": true, "revenue": 12.0, "joined": "2024-03-05"})
    );
    // The date count in meta.warnings stays.
    let warnings = v["meta"]["warnings"].to_string();
    assert!(
        warnings.contains("Employee.joined: 1 value(s) not read as date"),
        "{warnings}"
    );
}

#[test]
fn missing_sentinels_are_not_held() {
    let (v, _) = strict("sentinels.csv", "employee.schema.yaml");
    assert!(held(&v).is_empty(), "{:#?}", held(&v));
    for name in ["Park", "Choi"] {
        assert_eq!(
            entity(&v, name)["properties"],
            json!({"name": name}),
            "{name}"
        );
    }
    assert_eq!(entity(&v, "Lee")["properties"]["age"], 40);
    assert!(v["meta"]["warnings"].is_null(), "{}", v["meta"]["warnings"]);
}

#[test]
fn missing_required_names_the_property() {
    let (v, _) = strict("required.csv", "required.schema.yaml");
    let held = held(&v);
    let lee = held
        .iter()
        .find(|h| h["name"] == "Lee")
        .unwrap_or_else(|| panic!("Lee not held: {held:#?}"));
    assert_eq!(lee["kind"], "entity");
    assert_eq!(lee["reason"], "schema_violation");
    assert_eq!(lee["detail"]["missing"], json!(["dept"]));
    assert_eq!(entity(&v, "Kim")["properties"]["dept"], "Sales");
}

#[test]
fn nfd_and_nfc_keys_merge() {
    let nfc = "\u{c0bc}\u{c131}\u{c804}\u{c790}"; // 삼성전자, precomposed
    let raw = std::fs::read_to_string(fixture("nfd_nfc.csv")).unwrap();
    assert!(
        !raw.lines().nth(1).unwrap().contains(nfc),
        "row 1 must be NFD"
    );
    assert!(
        raw.lines().nth(2).unwrap().contains(nfc),
        "row 2 must be NFC"
    );

    let (v, _) = strict("nfd_nfc.csv", "company.schema.yaml");
    let samsung: Vec<&Value> = v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "Company" && e["properties"]["name"] != "LG")
        .collect();
    assert_eq!(samsung.len(), 1, "{samsung:#?}");
    assert_eq!(samsung[0]["properties"]["name"], nfc);
    assert_eq!(samsung[0]["provenance"].as_array().unwrap().len(), 2);
    // Evidence keeps the source's spelling: the first row is NFD.
    let ev = samsung[0]["provenance"][0]["evidence"].as_str().unwrap();
    assert!(!ev.contains(nfc), "{ev}");
    let strict_id = samsung[0]["id"].clone();

    // Without a schema, a column naming the company gives the NFD and NFC rows one
    // Company entity, with the same id as the schema run.
    let (v, _) = extract(&[&fixture("nfd_nfc_dim.csv"), "--offline"]);
    let companies: Vec<&Value> = v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "Company" && e["properties"]["name"] != "LG")
        .collect();
    assert_eq!(companies.len(), 1, "{companies:#?}");
    assert_eq!(companies[0]["properties"]["name"], nfc);
    assert_eq!(companies[0]["id"], strict_id);
    let linked = v["relations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["target_id"] == strict_id)
        .count();
    assert_eq!(
        linked, 3,
        "Kim (NFD), Lee and Jung (NFC) all work at one company"
    );
}

#[test]
fn offline_skips_model_repair_quietly() {
    let (v, err) = strict("required.csv", "required.schema.yaml");
    assert!(!held(&v).is_empty());
    assert!(!err.contains("repair failed"), "{err}");
    assert!(!err.contains(" WARN "), "{err}");
}

#[tokio::test]
async fn http_held_matches_cli() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    let app = http::router(engine);
    let schema = json!({
        "entity_types": [{"name": "Employee", "key": "name", "properties": {
            "name": {"type": "string", "required": true},
            "age": "integer",
            "score": {"type": "number", "minimum": 0, "maximum": 100},
            "level": {"type": "string", "enum": ["junior", "senior"]},
            "email": {"type": "string", "pattern": "^[^@\\s]+@[^@\\s]+$"},
            "active": "boolean",
            "revenue": "number",
            "joined": "date"
        }}]
    });
    let opts = json!({"schema_mode": "strict", "ontology_schema": schema}).to_string();
    let csv =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture("typed.csv"))).unwrap();
    let boundary = "VALUEREJECTIONS";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"typed.csv\"\r\nContent-Type: text/csv\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&csv);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\nContent-Type: application/json\r\n\r\n{opts}\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let req = Request::builder()
        .method("POST")
        .uri("/v1/ontology/extract")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let got: Value = serde_json::from_slice(&bytes).unwrap();
    let (cli, _) = strict("typed.csv", "employee.schema.yaml");
    // The file's place in the document is named by how it was sent (a path or an upload).
    let comparable = |v: &Value| -> Vec<Value> {
        held(v)
            .into_iter()
            .map(|mut h| {
                if let Some(p) = h["provenance"].as_object_mut() {
                    p.remove("doc");
                }
                h
            })
            .collect()
    };
    let (http_held, cli_held) = (comparable(&got), comparable(&cli));
    assert_eq!(http_held.len(), 7, "{http_held:#?}");
    assert_eq!(http_held, cli_held);
}

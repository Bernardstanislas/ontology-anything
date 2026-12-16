//! Dates and date-times are read on the calendar, with each table column's day-month
//! order proved by its own values, and a value that cannot be read is left out with a
//! `meta.warnings` line instead of going out as a `verified` date. Offline, no API key.

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

use ontology_engine::ir::{Entity, Relation};
use ontology_engine::pipeline::validator::validate_graph;
use ontology_engine::schema::{OntologySchema, SchemaMode};

const EV_CSV: &str = "event,starts_at,day
Launch,2024-03-05 14:30,13/02/2024
Review,2024-03-05T09:00:00+09:00,04/02/2024
Retro,yesterday,2024-02-30
";

const EV_SCHEMA: &str = "entity_types:
  - name: Event
    properties:
      name: { type: string, required: true }
      starts_at: { type: datetime }
      day: { type: date }
";

const PEOPLE_CSV: &str = "name,joined,first_seen
Ada,2023-13-01,2024
Bob,2024-03-05,2024-03
Cy,2024년 3월 5일,２０２４-０３-０５
Dee,03/04/2024,2024
Eve,05/06/2024,2024
";

const PEOPLE_SCHEMA: &str = "entity_types:
  - name: Person
    properties:
      name: { type: string, required: true }
      joined: { type: date }
      first_seen: { type: date }
";

/// `extract <csv> --offline -s <yaml> -m strict [extra]`, parsed.
fn extract(dir: &Path, csv: &str, schema: &str, extra: &[&str]) -> Value {
    std::fs::write(dir.join("in.csv"), csv).unwrap();
    std::fs::write(dir.join("schema.yaml"), schema).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(dir)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .args([
            "extract",
            "in.csv",
            "--offline",
            "-s",
            "schema.yaml",
            "-m",
            "strict",
        ])
        .args(extra)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is JSON")
}

fn props<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["properties"]["name"] == name)
        .map(|e| &e["properties"])
        .unwrap_or_else(|| panic!("no entity {name}: {v}"))
}

fn warnings(v: &Value) -> Vec<String> {
    v["meta"]["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(str::to_string))
        .collect()
}

#[test]
fn a_day_first_value_settles_the_column_and_off_calendar_values_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let v = extract(dir.path(), EV_CSV, EV_SCHEMA, &[]);
    assert_eq!(props(&v, "Launch")["day"], "2024-02-13");
    // 13/02/2024 in the same column proves day-first: 4 February, not 2 April.
    assert_eq!(props(&v, "Review")["day"], "2024-02-04");
    assert_eq!(props(&v, "Launch")["starts_at"], "2024-03-05T14:30:00");
    assert_eq!(
        props(&v, "Review")["starts_at"],
        "2024-03-05T09:00:00+09:00"
    );
    let retro = props(&v, "Retro");
    assert!(retro.get("day").is_none(), "{retro}");
    assert!(retro.get("starts_at").is_none(), "{retro}");
    let w = warnings(&v);
    assert!(
        w.contains(&"Event.day: 1 value(s) not read as date (invalid_date)".to_string()),
        "{w:?}"
    );
    assert!(
        w.contains(&"Event.starts_at: 1 value(s) not read as datetime (invalid_date)".to_string()),
        "{w:?}"
    );
}

#[test]
fn a_column_without_day_month_proof_reads_no_ambiguous_date() {
    let dir = tempfile::tempdir().unwrap();
    let v = extract(dir.path(), PEOPLE_CSV, PEOPLE_SCHEMA, &[]);
    // 2023-13-01 has no month 13.
    assert!(props(&v, "Ada").get("joined").is_none());
    // 03/04/2024 and 05/06/2024 fit both orders and nothing in the column proves one.
    assert!(props(&v, "Dee").get("joined").is_none());
    assert!(props(&v, "Eve").get("joined").is_none());
    let w = warnings(&v);
    assert!(
        w.contains(&"Person.joined: 2 value(s) not read as date (ambiguous_day_month)".to_string()),
        "{w:?}"
    );
    assert!(
        w.contains(&"Person.joined: 1 value(s) not read as date (invalid_date)".to_string()),
        "{w:?}"
    );
    // Partial dates, Korean dates and full-width digits read as before.
    assert_eq!(props(&v, "Ada")["first_seen"], "2024");
    assert_eq!(props(&v, "Bob")["first_seen"], "2024-03");
    assert_eq!(props(&v, "Bob")["joined"], "2024-03-05");
    assert_eq!(props(&v, "Cy")["joined"], "2024-03-05");
    assert_eq!(props(&v, "Cy")["first_seen"], "2024-03-05");
}

#[test]
fn the_auto_ontology_mcp_bundle_carries_no_off_calendar_date() {
    let dir = tempfile::tempdir().unwrap();
    let v = extract(dir.path(), EV_CSV, EV_SCHEMA, &["-f", "auto_ontology_mcp"]);
    // The `date` and `datetime` columns hold only read values; the verbatim cell text
    // stays in `_evidence`.
    let rows = v["records"][0]["records"].as_array().unwrap();
    let cols = |name: &str| -> Vec<Value> {
        let row = rows.iter().find(|r| r["name"] == name).unwrap();
        vec![row["day"].clone(), row["starts_at"].clone()]
    };
    assert_eq!(
        cols("Launch"),
        [json!("2024-02-13"), json!("2024-03-05T14:30:00")]
    );
    assert_eq!(
        cols("Review"),
        [json!("2024-02-04"), json!("2024-03-05T09:00:00+09:00")]
    );
    assert_eq!(cols("Retro"), [Value::Null, Value::Null]);
}

#[test]
fn the_validator_rejects_dates_off_the_calendar() {
    let schema: OntologySchema = serde_yaml::from_str(EV_SCHEMA).unwrap();
    let ent = |id: &str, props: Value| -> Entity {
        serde_json::from_value(json!({"id": id, "type": "Event", "properties": props})).unwrap()
    };
    let ents = [
        ent(
            "ok",
            json!({"name": "Launch", "day": "2024-02-29", "starts_at": "2024-03-05T14:30:00"}),
        ),
        ent("bad_day", json!({"name": "Retro", "day": "2024-02-30"})),
        ent(
            "bad_time",
            json!({"name": "Sync", "starts_at": "yesterday"}),
        ),
        ent("next", json!({"name": "Plan", "day": "next Tuesday"})),
    ];
    let v = validate_graph(&schema, SchemaMode::Strict, &ents, &[] as &[Relation]);
    let mismatched: Vec<&str> = v
        .iter()
        .filter(|x| x.code == "PROPERTY_TYPE_MISMATCH")
        .map(|x| x.item_id.as_str())
        .collect();
    assert_eq!(mismatched, ["bad_day", "bad_time", "next"], "{v:#?}");
}

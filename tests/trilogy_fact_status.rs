//! Fact status for auto-ontology-mcp (AOM-225, commit 3db7a228): a corrected value is
//! `superseded`, a withdrawn one `retracted`, and a relation that ended where a newer one
//! of its slot starts is `superseded`.
//!
//! The example is a household's November expenses: rent was first written as 1,000 and
//! then corrected to 1,200, a 50 taxi fare was withdrawn, and 300 of groceries stands.
//! The current facts add up to 1,500; reading every value as current gives 2,550. The
//! model is a mock (no network) that marks the old rent and the taxi fare, and also marks
//! the groceries without any correction in the source, which the engine must not trust.
//!
//! The `auto_ontology_mcp` output is loaded into a small stand-in of the store's
//! `add_records` (rows matched by key whatever their status, `null` clearing a column,
//! `_status` kept as the row's status, changed values moved to a history), and the sum
//! over rows whose `_status` is not `superseded` or `retracted` must be 1,500.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::pipeline::fact_status::PROMPT_RULE;
use ontology_engine::provider::mock::MockModelProvider;
use ontology_engine::schema::{ExtractionOptions, OntologySchema, OutputFormat, SchemaMode};

const EXPENSES: &str = "November expenses for the household.\n\
Rent 1,000 paid on 2026-11-01. Correction: the rent was 1,200, not 1,000.\n\
Taxi fare 50 paid on 2026-11-03. The taxi fare claim was withdrawn because it was a duplicate.\n\
Groceries 300 paid on 2026-11-05.\n\
Rent was paid from Checking until 2026-11-15. From 2026-11-15 rent is paid from Savings.\n";

/// The same household without any correction or withdrawal.
const PLAIN: &str = "November expenses for the household.\n\
Groceries 300 paid on 2026-11-05.\n";

fn schema() -> OntologySchema {
    serde_json::from_value(json!({
        "entity_types": [
            {"name": "Expense", "description": "Money spent",
             "properties": {
                "name": {"type": "string", "required": true},
                "amount": {"type": "number"},
                "paid_on": {"type": "date"}
             }, "keys": ["name"]},
            {"name": "Account", "description": "A bank account",
             "properties": {"name": {"type": "string", "required": true}},
             "keys": ["name"]}
        ],
        "relation_types": [
            {"name": "PAID_FROM", "source": "Expense", "target": "Account",
             "cardinality": "many_to_one"}
        ]
    }))
    .unwrap()
}

/// What the model answers: every fact it sees, with the statuses it claims.
fn reply(user: &str) -> Value {
    let mut ents = Vec::new();
    let mut rels = Vec::new();
    if user.contains("Rent 1,000") {
        ents.push(json!({"id": "rent_old", "type": "Expense", "name": "Rent",
            "properties": {"amount": 1000, "paid_on": "2026-11-01"},
            "status": "superseded", "evidence": "Rent 1,000 paid on 2026-11-01"}));
        ents.push(json!({"id": "rent", "type": "Expense", "name": "Rent",
            "properties": {"amount": 1200, "paid_on": "2026-11-01"},
            "evidence": "the rent was 1,200"}));
    }
    if user.contains("Taxi fare 50") {
        ents.push(json!({"id": "taxi", "type": "Expense", "name": "Taxi fare",
            "properties": {"amount": 50, "paid_on": "2026-11-03"},
            "status": "retracted", "retracted_reason": "it was a duplicate",
            "evidence": "Taxi fare 50 paid on 2026-11-03"}));
    }
    if user.contains("Groceries 300") {
        // A claim the source does not back: nothing corrects or withdraws the groceries.
        ents.push(json!({"id": "groc", "type": "Expense", "name": "Groceries",
            "properties": {"amount": 300, "paid_on": "2026-11-05"},
            "status": "superseded", "evidence": "Groceries 300 paid on 2026-11-05"}));
    }
    if user.contains("from Checking") {
        ents.push(
            json!({"id": "chk", "type": "Account", "name": "Checking", "evidence": "Checking"}),
        );
        ents.push(
            json!({"id": "sav", "type": "Account", "name": "Savings", "evidence": "Savings"}),
        );
        rels.push(
            json!({"type": "PAID_FROM", "source_id": "rent", "target_id": "chk",
            "properties": {"valid_until": "2026-11-15"},
            "evidence": "Rent was paid from Checking until 2026-11-15"}),
        );
        rels.push(
            json!({"type": "PAID_FROM", "source_id": "rent", "target_id": "sav",
            "properties": {"valid_from": "2026-11-15"},
            "evidence": "From 2026-11-15 rent is paid from Savings"}),
        );
    }
    json!({"entities": ents, "relations": rels})
}

fn engine() -> (Arc<OntologyEngine>, Arc<Mutex<Vec<String>>>) {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let p = prompts.clone();
    let mock = MockModelProvider::new("expenses").with_handler(move |req, _| {
        if !req.system_prompt.starts_with("SCHEMA_EXTRACTION") {
            return Ok(json!({"entities": [], "relations": []}).to_string());
        }
        p.lock().unwrap().push(req.system_prompt.clone());
        Ok(reply(&req.user_prompt).to_string())
    });
    engine.register_provider(Arc::new(mock), true);
    (engine, prompts)
}

async fn extract(engine: &Arc<OntologyEngine>, text: &str, format: OutputFormat) -> Value {
    engine
        .extract_sync(
            text.as_bytes(),
            "expenses.txt".to_string(),
            Some("text/plain".to_string()),
            ExtractionOptions {
                schema_mode: SchemaMode::Strict,
                output_format: format,
                ontology_schema: Some(schema()),
                loss_report: true,
                ..Default::default()
            },
        )
        .await
        .expect("extraction")
}

/// One row of the stand-in store.
#[derive(Debug, Default)]
struct Row {
    values: BTreeMap<String, Value>,
    status: String,
    retracted_reason: Option<String>,
    history: Vec<BTreeMap<String, Value>>,
}

/// auto-ontology-mcp's `add_records` as far as this test needs it: a row matches by its
/// key columns (`lower(trim())`) whatever its status; a match updates the given columns
/// (`null` clears one) and moves the old values to the history; `_status` and
/// `_retracted_reason` are kept when given, and a new row is `unverified` by default.
fn load(out: &Value) -> BTreeMap<String, Vec<Row>> {
    let mut store: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    let keys_of = |entity: &str| -> Vec<String> {
        out["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == entity)
            .and_then(|d| d["keys"].as_array())
            .map(|k| k.iter().map(|x| x.as_str().unwrap().to_string()).collect())
            .unwrap_or_default()
    };
    for batch in out["records"].as_array().unwrap() {
        let entity = batch["entity"].as_str().unwrap();
        let keys = keys_of(entity);
        assert!(!keys.is_empty(), "{entity} states its keys");
        let rows = store.entry(entity.to_string()).or_default();
        for rec in batch["records"].as_array().unwrap() {
            let rec = rec.as_object().unwrap();
            let key: Vec<String> = keys
                .iter()
                .map(|k| rec[k].as_str().unwrap().trim().to_lowercase())
                .collect();
            let at = rows.iter().position(|r| {
                keys.iter()
                    .map(|k| r.values[k].as_str().unwrap().trim().to_lowercase())
                    .collect::<Vec<_>>()
                    == key
            });
            let row = match at {
                Some(i) => &mut rows[i],
                None => {
                    rows.push(Row {
                        status: "unverified".into(),
                        ..Default::default()
                    });
                    rows.last_mut().unwrap()
                }
            };
            let mut previous = BTreeMap::new();
            for (k, v) in rec.iter().filter(|(k, _)| !k.starts_with('_')) {
                let old = row.values.insert(k.clone(), v.clone());
                if at.is_some() && old.as_ref() != Some(v) {
                    previous.insert(k.clone(), old.unwrap_or(Value::Null));
                }
            }
            if !previous.is_empty() {
                row.history.push(previous);
            }
            if let Some(s) = rec.get("_status").and_then(Value::as_str) {
                row.status = s.to_string();
            }
            if let Some(r) = rec.get("_retracted_reason").and_then(Value::as_str) {
                row.retracted_reason = Some(r.to_string());
            }
        }
    }
    store
}

fn amount(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.replace(',', "").parse().ok()))
        .unwrap_or_else(|| panic!("amount {v} is a number"))
}

fn is_current(status: &str) -> bool {
    !matches!(status, "superseded" | "retracted")
}

#[tokio::test]
async fn current_facts_add_up_to_1500_in_the_store() {
    let (engine, prompts) = engine();
    let out = extract(&engine, EXPENSES, OutputFormat::AutoOntologyMcp).await;
    assert_eq!(out["meta"]["contract_version"], "1.4");
    assert!(
        prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains(PROMPT_RULE)),
        "a source that corrects and withdraws facts asks the model for their status"
    );

    let store = load(&out);
    let expenses = &store["Expense"];
    let current: f64 = expenses
        .iter()
        .filter(|r| is_current(&r.status))
        .map(|r| amount(&r.values["amount"]))
        .sum();
    let every_value: f64 = expenses
        .iter()
        .map(|r| {
            amount(&r.values["amount"])
                + r.history
                    .iter()
                    .filter_map(|h| h.get("amount"))
                    .map(amount)
                    .sum::<f64>()
        })
        .sum();
    assert_eq!(current, 1500.0, "rows: {expenses:#?}");
    assert_eq!(
        every_value, 2550.0,
        "the old and withdrawn values stay in the store"
    );

    let row = |name: &str| {
        expenses
            .iter()
            .find(|r| r.values["name"] == name)
            .unwrap_or_else(|| panic!("{name} row in {expenses:#?}"))
    };
    let rent = row("Rent");
    assert_eq!(rent.status, "unverified");
    assert_eq!(amount(&rent.values["amount"]), 1200.0);
    assert_eq!(
        rent.history
            .iter()
            .filter_map(|h| h.get("amount"))
            .map(amount)
            .collect::<Vec<_>>(),
        vec![1000.0],
        "the corrected rent is kept in the row's history"
    );
    let taxi = row("Taxi fare");
    assert_eq!(taxi.status, "retracted");
    assert!(
        taxi.retracted_reason
            .as_deref()
            .is_some_and(|r| r.contains("duplicate")),
        "{taxi:?}"
    );
    assert_eq!(
        row("Groceries").status,
        "unverified",
        "an unbacked claim is dropped"
    );

    // The relation that ended where the next one starts is history.
    let rent_concept = out["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|c| c["name"] == "Rent")
        .expect("Rent concept");
    let rels = rent_concept["relations"].as_array().unwrap();
    let to = |target: &str| {
        rels.iter()
            .find(|r| r["target"] == target)
            .unwrap_or_else(|| panic!("paid_from {target} in {rels:?}"))
    };
    assert_eq!(to("Checking")["status"], "superseded");
    assert!(to("Savings").get("status").is_none());
}

#[tokio::test]
async fn statuses_reach_the_property_graph_and_the_loss_report() {
    let (engine, _) = engine();
    let pg = extract(&engine, EXPENSES, OutputFormat::PropertyGraph).await;
    let ents = pg["entities"].as_array().unwrap();
    let status_of = |name: &str| -> Vec<Option<&str>> {
        ents.iter()
            .filter(|e| e["properties"]["name"] == name)
            .map(|e| e.get("status").and_then(Value::as_str))
            .collect()
    };
    let mut rent = status_of("Rent");
    rent.sort();
    assert_eq!(rent, vec![None, Some("superseded")]);
    assert_eq!(status_of("Taxi fare"), vec![Some("retracted")]);
    assert_eq!(status_of("Groceries"), vec![None]);
    let taxi = ents
        .iter()
        .find(|e| e["properties"]["name"] == "Taxi fare")
        .unwrap();
    assert!(taxi["retracted_reason"]
        .as_str()
        .unwrap()
        .contains("duplicate"));
    let ended: Vec<&Value> = pg["relations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r.get("status").is_some())
        .collect();
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["status"], "superseded");
    assert_eq!(ended[0]["properties"]["valid_until"], "2026-11-15");
    assert_eq!(
        pg["meta"]["loss_report"]["fact_status"],
        json!({"kept": 3, "total": 3})
    );

    for format in [OutputFormat::Turtle, OutputFormat::JsonLd] {
        let out = extract(&engine, EXPENSES, format).await;
        let report = &out["meta"]["loss_report"];
        assert_eq!(
            report["fact_status"],
            json!({"kept": 3, "total": 3}),
            "{format:?}"
        );
    }
    let graphml = extract(&engine, EXPENSES, OutputFormat::GraphMl).await;
    let report = &graphml["meta"]["loss_report"];
    assert_eq!(report["fact_status"]["total"], 3);
    assert!(
        report["losses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["feature"] == "fact_status"),
        "a format without the status reports it lost: {report}"
    );
}

#[tokio::test]
async fn a_source_without_corrections_keeps_the_plain_prompt_and_no_status() {
    let (engine, prompts) = engine();
    let out = extract(&engine, PLAIN, OutputFormat::AutoOntologyMcp).await;
    let prompts = prompts.lock().unwrap();
    assert!(!prompts.is_empty());
    assert!(prompts.iter().all(|p| !p.contains(PROMPT_RULE)));
    let rows: Vec<&Value> = out["records"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|b| b["records"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].get("_status").is_none(), "{rows:?}");
}

/// Loads the output into a real auto-ontology-mcp store and queries the current facts.
/// Needs Python with `auto_ontology_mcp` importable (`AOM_PYTHON`, default `python3`);
/// run with `cargo test --test trilogy_fact_status -- --ignored`.
#[tokio::test]
#[ignore = "needs auto-ontology-mcp installed"]
async fn a_real_store_answers_1500() {
    let (engine, _) = engine();
    let out = extract(&engine, EXPENSES, OutputFormat::AutoOntologyMcp).await;
    let dir = tempfile::tempdir().unwrap();
    let payload = dir.path().join("out.json");
    std::fs::write(&payload, out.to_string()).unwrap();
    let table = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "Expense")
        .and_then(|d| d["table"].as_str())
        .expect("Expense table");
    let script = r#"
import json, sys
from auto_ontology_mcp.config import Settings
from auto_ontology_mcp.knowledge import KNOWLEDGE_DS
from auto_ontology_mcp.service import OntologyService
from auto_ontology_mcp.trilogy import ingest_ontology_anything
svc = OntologyService(Settings.from_env())
ingest_ontology_anything(svc, json.load(open(sys.argv[1])))
sql = "SELECT SUM(amount) AS s FROM {} WHERE _status NOT IN ('superseded','retracted')"
print(json.dumps(svc.run_sql(sql.format(sys.argv[2]), datasource=KNOWLEDGE_DS), default=str))
all_rows = "SELECT name, amount, _status, _retracted_reason, _value_history FROM {}"
print(json.dumps(svc.run_sql(all_rows.format(sys.argv[2]), datasource=KNOWLEDGE_DS), default=str))
"#;
    let python = std::env::var("AOM_PYTHON").unwrap_or_else(|_| "python3".into());
    let run = std::process::Command::new(python)
        .args(["-c", script, payload.to_str().unwrap(), table])
        .env("AUTO_ONTOLOGY_HOME", dir.path())
        .output()
        .expect("python runs");
    let text = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let sum = text.lines().next().unwrap_or_default();
    assert!(sum.contains("1500"), "{text}");
    // The old rent and the withdrawn taxi fare are still in the store.
    assert!(
        text.contains("retracted") && text.contains("1000"),
        "{text}"
    );
}

//! Business tables people really make (sales reports, quotes, stock lists, accounting
//! exports) read without a model: total, average and footnote rows are no entities and are
//! reported, and numbers written with grouping, currency, `%` or accounting brackets are
//! numbers with their unit. Offline, no network, no key.
#![cfg(feature = "documents")]

#[path = "../crates/oa-convert/tests/fixtures/mod.rs"]
mod fixtures;

use std::sync::Arc;

use serde_json::Value;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OntologySchema, OutputFormat, SchemaMode};

const TITLE_ROWS: &[u8] = include_bytes!("fixtures/business_tables/title_rows.csv");
const MONEY: &[u8] = include_bytes!("fixtures/business_tables/money.csv");
const SCORES: &[u8] = include_bytes!("fixtures/business_tables/scores.csv");

fn engine() -> Arc<OntologyEngine> {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    engine
}

async fn extract(data: &[u8], name: &str, opts: ExtractionOptions) -> Value {
    let ct = ontology_engine::cli::content_type_for(std::path::Path::new(name));
    engine()
        .extract_sync(data, name.to_string(), ct.map(str::to_string), opts)
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn as_format(format: OutputFormat) -> ExtractionOptions {
    ExtractionOptions {
        schema_mode: SchemaMode::Auto,
        output_format: format,
        ..Default::default()
    }
}

async fn offline(data: &[u8], name: &str) -> Value {
    extract(data, name, as_format(OutputFormat::PropertyGraph)).await
}

fn names(doc: &Value) -> Vec<&str> {
    let mut n: Vec<&str> = doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap_or(""))
        .collect();
    n.sort();
    n
}

fn entity<'a>(doc: &'a Value, name: &str) -> &'a Value {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["properties"]["name"] == name)
        .unwrap_or_else(|| panic!("no entity {name}: {doc}"))
}

/// Type and unit of a property of the induced schema.
fn prop<'a>(doc: &'a Value, key: &str) -> (&'a str, Option<&'a str>) {
    let p = doc["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|t| t["properties"].get(key))
        .unwrap_or_else(|| panic!("no property {key}: {}", doc["schema"]));
    (p["type"].as_str().unwrap(), p["unit"].as_str())
}

fn warnings(doc: &Value) -> Vec<&str> {
    doc["meta"]["warnings"]
        .as_array()
        .map(|w| w.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn assert_no_repeats(doc: &Value) {
    let w = warnings(doc);
    for (i, a) in w.iter().enumerate() {
        for b in &w[i + 1..] {
            assert!(!a.contains(b) && !b.contains(a), "warning repeated: {w:?}");
        }
    }
}

#[tokio::test]
async fn sales_report_leaves_out_its_total_and_footnote_and_reads_grouped_numbers() {
    let doc = offline(TITLE_ROWS, "title_rows.csv").await;
    assert_eq!(names(&doc), ["김철수", "이영희"], "{doc}");
    let (ty, unit) = prop(&doc, "매출액_원");
    assert!(matches!(ty, "integer" | "number"), "{ty}");
    assert_eq!(unit, Some("KRW"), "the header names won");
    let kim = entity(&doc, "김철수");
    assert_eq!(kim["properties"]["매출액_원"], 1_200_000);
    assert_eq!(entity(&doc, "이영희")["properties"]["매출액_원"], 980_000);
    // The fact stays grounded at its name cell, as written.
    let p = &kim["provenance"][0];
    assert_eq!(p["evidence"], "김철수");
    let text = std::str::from_utf8(TITLE_ROWS).unwrap();
    let (s, e) = (
        p["char_start"].as_u64().unwrap() as usize,
        p["char_end"].as_u64().unwrap() as usize,
    );
    assert_eq!(
        text.chars().skip(s).take(e - s).collect::<String>(),
        "김철수"
    );

    let w = warnings(&doc);
    let left: Vec<&&str> = w.iter().filter(|w| w.contains("left out")).collect();
    assert_eq!(
        left,
        [&"table title_rows: 1 total row (line 7) and 1 footnote row (line 8: \"※ 매출액은 부가세 별도\") left out"],
        "{w:?}"
    );
    assert_eq!(
        w.iter()
            .filter(|w| w.contains("title rows skipped"))
            .count(),
        1,
        "{w:?}"
    );
    assert_no_repeats(&doc);
}

#[tokio::test]
async fn strict_schema_reads_the_same_report_without_the_footnote() {
    let schema: OntologySchema = serde_yaml::from_str(
        r#"
entity_types:
  - name: SalesRep
    keys: [담당자]
    properties:
      담당자: { type: string }
      지역: { type: string }
      매출액: { type: integer }
"#,
    )
    .unwrap();
    let opts = ExtractionOptions {
        schema_mode: SchemaMode::Strict,
        ontology_schema: Some(schema),
        ..Default::default()
    };
    let doc = extract(TITLE_ROWS, "title_rows.csv", opts).await;
    let reps: Vec<&Value> = doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "SalesRep")
        .collect();
    assert_eq!(reps.len(), 2, "{doc}");
    assert_eq!(names(&doc), ["김철수", "이영희"]);
    assert!(!doc.to_string().contains("\"담당자\":\"※"), "{doc}");
    let w = warnings(&doc);
    assert!(
        w.iter().any(|w| w.contains("1 total row (line 7)")
            && w.contains("1 footnote row (line 8: \"※ 매출액은 부가세 별도\")")),
        "{w:?}"
    );
    assert_no_repeats(&doc);
}

#[tokio::test]
async fn currency_percent_and_accounting_numbers_get_types_and_units() {
    let doc = offline(MONEY, "money.csv").await;
    assert_eq!(names(&doc), ["Gadget", "Gizmo", "Widget"], "{doc}");
    assert_eq!(prop(&doc, "price"), ("number", Some("USD")));
    assert_eq!(prop(&doc, "discount"), ("number", Some("%")));
    assert_eq!(prop(&doc, "stock"), ("integer", None));
    assert_eq!(prop(&doc, "revenue"), ("integer", Some("KRW")));
    let w = &entity(&doc, "Widget")["properties"];
    assert_eq!(w["price"], 1234.56);
    assert_eq!(w["discount"], 12.5);
    assert_eq!(w["stock"], -20);
    assert_eq!(w["revenue"], 1_200_000);
    assert_eq!(entity(&doc, "Gizmo")["properties"]["stock"], 1024);
    assert_eq!(
        warnings(&doc),
        ["table money: 1 total row (line 5) left out"]
    );

    let doc = offline(SCORES, "scores.csv").await;
    assert_eq!(names(&doc), ["Alice", "Bob"], "{doc}");
    assert_eq!(prop(&doc, "score").0, "integer");
    assert_eq!(
        warnings(&doc),
        ["table scores: 1 total row (line 4) left out"]
    );
}

#[tokio::test]
async fn a_company_called_total_and_mixed_currencies_stay_as_written() {
    let doc = offline(
        b"company,city,sector\nAcme,Seoul,tech\nTotal,Paris,energy\nBeta,Busan,retail\n",
        "companies.csv",
    )
    .await;
    assert_eq!(names(&doc), ["Acme", "Beta", "Total"], "{doc}");
    assert_eq!(entity(&doc, "Total")["properties"]["city"], "Paris");
    assert!(warnings(&doc).iter().all(|w| !w.contains("left out")));

    let doc = offline(b"item,price\nX,$10\nY,\xe2\x82\xac20\nZ,$5\n", "mixed.csv").await;
    assert_eq!(prop(&doc, "price"), ("string", None));
    assert_eq!(entity(&doc, "Y")["properties"]["price"], "€20");

    // Codes with leading zeros and plain numbers keep their old reading.
    let doc = offline(b"name,code,qty\nA,007,1\nB,010,2\n", "codes.csv").await;
    assert_eq!(prop(&doc, "code").0, "string");
    assert_eq!(prop(&doc, "qty"), ("integer", None));
}

#[tokio::test]
async fn subtotals_proven_by_their_sum_and_stated_units() {
    let csv = "(단위: 천원)\n\n\
               지점,담당,매출\n\
               강남,김,\"1,000\"\n\
               서초,이,\"2,000\"\n\
               소계,,\"3,000\"\n\
               부산,박,\"4,000\"\n\
               총계,,\"7,000\"\n\
               출처: 내부 집계\n";
    let doc = offline(csv.as_bytes(), "branches.csv").await;
    assert_eq!(names(&doc), ["강남", "부산", "서초"], "{doc}");
    assert_eq!(prop(&doc, "매출"), ("integer", Some("천원")));
    let w = warnings(&doc);
    assert!(
        w.contains(
            &"table branches: 2 total rows (line 6, line 8) and 1 footnote row (line 9: \"출처: 내부 집계\") left out"
        ),
        "{w:?}"
    );
}

#[tokio::test]
async fn spreadsheet_and_html_tables_leave_out_their_totals() {
    let xlsx = fixtures::xlsx(&[(
        "Orders",
        &[
            &["customer", "city", "amount"],
            &["Acme", "Seoul", "1,200"],
            &["Globex", "Busan", "800"],
            &["Grand Total", "", "2,000"],
        ],
    )]);
    let doc = offline(&xlsx, "orders.xlsx").await;
    assert_eq!(names(&doc), ["Acme", "Globex"], "{doc}");
    assert_eq!(entity(&doc, "Acme")["properties"]["amount"], 1200);
    let w = warnings(&doc);
    assert!(
        w.iter()
            .any(|w| w.starts_with("table Orders: 1 total row (cell A4") && w.ends_with("left out")),
        "{w:?}"
    );

    let html = b"<html><body><table>\
        <tr><th>name</th><th>city</th><th>amount</th></tr>\
        <tr><td>Acme</td><td>Seoul</td><td>10</td></tr>\
        <tr><td>Beta</td><td>Busan</td><td>20</td></tr>\
        <tr><td>Total</td><td></td><td>30</td></tr>\
        </table></body></html>";
    let doc = offline(html, "t.html").await;
    assert_eq!(names(&doc), ["Acme", "Beta"], "{doc}");
    assert!(warnings(&doc).iter().any(|w| w.contains("1 total row")));
}

/// The serialized output as one text: a text format's content or files, else the JSON.
fn text(v: &Value) -> String {
    if let Some(c) = v.get("content").and_then(Value::as_str) {
        return c.to_string();
    }
    if let Some(files) = v.get("files").and_then(Value::as_object) {
        return files
            .values()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    v.to_string()
}

#[tokio::test]
async fn every_format_writes_the_numbers_as_numbers() {
    // auto-ontology-mcp: number and integer columns with their unit, numbers in records.
    let aom = extract(MONEY, "money.csv", as_format(OutputFormat::AutoOntologyMcp)).await;
    let cols = aom["entities"][0]["columns"].as_array().unwrap();
    let col = |n: &str| cols.iter().find(|c| c["name"] == n).unwrap();
    assert_eq!(col("price")["type"], "number");
    assert_eq!(col("price")["unit"], "USD");
    assert_eq!(col("stock")["type"], "integer");
    let records = aom["records"][0]["records"].as_array().unwrap();
    assert_eq!(records.len(), 3);
    assert!(records
        .iter()
        .any(|r| r["price"] == 1234.56 && r["stock"] == -20));

    let ld = extract(MONEY, "money.csv", as_format(OutputFormat::JsonLd)).await;
    let widget = ld["@graph"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "Widget")
        .unwrap();
    assert_eq!(widget["price"], 1234.56);
    assert_eq!(widget["stock"], -20);

    let ttl = text(&extract(MONEY, "money.csv", as_format(OutputFormat::Turtle)).await);
    assert!(ttl.contains("\"1234.56\"^^xsd:double"), "{ttl}");
    assert!(ttl.contains("\"-20\"^^xsd:integer"), "{ttl}");

    let neo = text(&extract(MONEY, "money.csv", as_format(OutputFormat::Neo4jCsv)).await);
    assert!(
        neo.contains("price:double") && neo.contains("stock:long"),
        "{neo}"
    );
    assert!(neo.contains("1234.56") && neo.contains(",-20,"), "{neo}");

    let gml = text(&extract(MONEY, "money.csv", as_format(OutputFormat::GraphMl)).await);
    assert!(
        gml.contains("attr.name=\"price\" attr.type=\"double\""),
        "{gml}"
    );
    assert!(
        gml.contains("attr.name=\"stock\" attr.type=\"long\""),
        "{gml}"
    );

    // Mermaid draws entities only: the total row is not among them.
    let mmd = text(&extract(MONEY, "money.csv", as_format(OutputFormat::Mermaid)).await);
    assert!(
        mmd.contains("Widget") && !mmd.contains("\"Total<br/>"),
        "{mmd}"
    );
}

//! JSON and JSON Lines as real pipelines write them are read without a model: a cut-off
//! or broken JSON Lines line is skipped, `NaN` and `Infinity` are null, comments are
//! whitespace, numbers past `f64` are kept as written, a document cut off before it
//! closes keeps its finished records, and a repeated key keeps (and quotes) its last
//! value. Each repair is a warning with counts and line numbers. A declared JSON file
//! that reads nowhere is a format error with its line and column. Offline, no API key.
#![cfg(feature = "documents")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde_json::Value;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::error::EngineError;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OutputFormat};

fn engine() -> Arc<OntologyEngine> {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    engine
}

async fn extract(data: &str, name: &str) -> Result<Value, EngineError> {
    let ct = ontology_engine::cli::content_type_for(Path::new(name));
    engine()
        .extract_sync(
            data.as_bytes(),
            name.to_string(),
            ct.map(str::to_string),
            ExtractionOptions {
                output_format: OutputFormat::PropertyGraph,
                ..Default::default()
            },
        )
        .await
}

async fn read(data: &str, name: &str) -> Value {
    extract(data, name)
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn entities(doc: &Value) -> &Vec<Value> {
    doc["entities"].as_array().unwrap()
}

fn warnings(doc: &Value) -> Vec<String> {
    doc["meta"]["warnings"]
        .as_array()
        .map(|w| w.iter().map(|s| s.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

/// Every quote of every fact is the source text at its char offsets.
fn spans_quote_source(doc: &Value, text: &str) {
    let chars: Vec<char> = text.chars().collect();
    let facts = entities(doc)
        .iter()
        .chain(doc["relations"].as_array().unwrap());
    let mut n = 0;
    for f in facts {
        for p in f["provenance"].as_array().unwrap() {
            let (Some(a), Some(b)) = (p["char_start"].as_u64(), p["char_end"].as_u64()) else {
                continue;
            };
            let quoted: String = chars[a as usize..b as usize].iter().collect();
            assert_eq!(quoted, p["evidence"].as_str().unwrap(), "{p}");
            n += 1;
        }
    }
    assert!(n > 0, "no located provenance");
}

fn big_jsonl_cut() -> String {
    let mut s: Vec<String> = (0..2000)
        .map(|i| format!("{{\"name\": \"p{i}\", \"n\": {i}}}"))
        .collect();
    s.push("{\"name\":\"trunc".to_string());
    s.join("\n")
}

fn scratch(name: &str, data: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "oa-lenient-json-{}-{}",
        std::process::id(),
        name.replace('.', "-")
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    path
}

fn cli(path: &Path) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .arg("extract")
        .arg(path)
        .arg("--offline")
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[tokio::test]
async fn cut_off_last_jsonl_line_keeps_every_finished_record() {
    let text = big_jsonl_cut();
    let doc = read(&text, "big.jsonl").await;
    let es = entities(&doc);
    assert_eq!(es.len(), 2000);
    assert!(es.iter().all(|e| e["type"] == "Big"), "{}", es[0]);
    let garbage = es
        .iter()
        .flat_map(|e| e["properties"].as_object().unwrap().values())
        .filter(|v| v.as_str().is_some_and(|s| s.starts_with(['{', '"'])))
        .count();
    assert_eq!(garbage, 0);
    let w = warnings(&doc);
    assert!(
        w.iter()
            .any(|w| w.contains("1 broken or cut-off line") && w.contains("line 2001")),
        "{w:?}"
    );
    assert!(
        !w.iter().any(|w| w.contains("trunc")),
        "values are never quoted: {w:?}"
    );
    assert_eq!(doc["meta"]["partial"], true);
    spans_quote_source(&doc, &text);
}

#[test]
fn cli_reads_cut_off_jsonl_offline() {
    let path = scratch("big.jsonl", &big_jsonl_cut());
    let (_, out, err) = cli(&path);
    let doc: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {err}"));
    assert_eq!(entities(&doc).len(), 2000);
    assert!(warnings(&doc).iter().any(|w| w.contains("line 2001")));
    assert!(!err.contains("--offline needs --schema"), "{err}");
}

#[tokio::test]
async fn broken_middle_jsonl_line_is_skipped_with_one_warning() {
    let text = "{\"name\": \"a\", \"n\": 1}\n{\"name\": \"b\", BROKEN\n{\"name\": \"c\", \"n\": 3}\n{\"name\": \"d\", \"n\": 4}\n";
    let doc = read(text, "mid.jsonl").await;
    let names: Vec<&str> = entities(&doc)
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "c", "d"]);
    let w = warnings(&doc);
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("line 2"), "{w:?}");
    spans_quote_source(&doc, text);
}

#[test]
fn jsonl_table_parser_skips_broken_lines_too() {
    use ontology_engine::pipeline::grounded_v2::structured;
    let text =
        "{\"name\": \"a\", \"n\": 1}\n{\"name\": \"b\", BROKEN\n{\"name\": \"c\", \"n\": 3}\n";
    let p = structured::detect_and_parse(text, "").expect("read as JSON Lines");
    assert_eq!(p.kind, structured::StructuredKind::Jsonl);
    assert_eq!(p.tables[0].rows.len(), 2);
    for row in &p.tables[0].rows {
        for c in row.iter().flatten() {
            let quoted: String = text
                .chars()
                .skip(c.char_start)
                .take(c.char_end - c.char_start)
                .collect();
            assert_eq!(quoted, c.value);
        }
    }
    let w = structured::table_warning(text, "application/x-ndjson").unwrap();
    assert!(
        w.contains("1 broken or cut-off line skipped (line 2)"),
        "{w}"
    );
    // Lines that are mostly JSON objects are never cut on commas as CSV.
    let two = "{\"name\": \"a\"}\n{\"name\": \"b\", BROKEN\n";
    assert!(structured::detect_and_parse(two, "")
        .is_none_or(|p| p.kind != structured::StructuredKind::Csv));
}

const TOKENS: &str = r#"// exported by a Python job; comments as in VS Code settings
{
  /* the team, "with" a quote in a comment */
  "people": [
    {"name": "Ana Lima", "score": NaN, "site": "http://x/a//b", "ünits": 1},
    {"name": "Bo", "score": Infinity, "mass": 1e400},
    {"name": "Cy", "score": -Infinity, "id": 12345678901234567890123}
  ]
}
"#;

#[tokio::test]
async fn nan_infinity_comments_and_huge_numbers_read() {
    let doc = read(TOKENS, "tokens.json").await;
    let es = entities(&doc);
    let people: Vec<&Value> = es.iter().filter(|e| e["type"] == "Person").collect();
    assert_eq!(people.len(), 3, "{es:?}");
    let by = |n: &str| {
        people
            .iter()
            .find(|e| e["properties"]["name"] == n)
            .unwrap_or_else(|| panic!("{n}"))
    };
    assert_eq!(by("Ana Lima")["properties"]["site"], "http://x/a//b");
    assert_eq!(by("Bo")["properties"]["mass"], "1e400");
    assert_eq!(by("Cy")["properties"]["id"], "12345678901234567890123");
    assert!(people
        .iter()
        .all(|e| e["properties"].get("score").is_none()));
    let w = warnings(&doc);
    assert!(
        w.iter()
            .any(|w| w.contains("3 NaN or Infinity values read as null")),
        "{w:?}"
    );
    let ptr: Vec<&str> = by("Bo")["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["pointer"].as_str())
        .collect();
    assert!(ptr.contains(&"/people/1/mass"), "{ptr:?}");
    spans_quote_source(&doc, TOKENS);
}

#[test]
fn library_path_reads_tokens_with_warnings() {
    let (prebuilt, w) =
        ontology_engine::schema::tree_induce::induce_text(TOKENS, "application/json", "t.json")
            .expect("read as a tree");
    assert_eq!(
        prebuilt
            .entities
            .iter()
            .filter(|e| e.entity_type == "Person")
            .count(),
        3
    );
    assert!(w.iter().any(|w| w.contains("NaN or Infinity")), "{w:?}");
    // Strict JSON gets no warning.
    let (_, w) = ontology_engine::schema::tree_induce::induce_text(
        r#"{"people": [{"name": "A"}, {"name": "B"}]}"#,
        "application/json",
        "t.json",
    )
    .unwrap();
    assert!(w.is_empty(), "{w:?}");
}

#[tokio::test]
async fn cut_off_document_keeps_finished_records_only() {
    let text = "{\"people\": [\n  {\"name\": \"A\", \"age\": 1},\n  {\"name\": \"B\", \"age\": 2},\n  {\"name\": \"C\", \"ag";
    let doc = read(text, "cut.json").await;
    let names: Vec<&str> = entities(&doc)
        .iter()
        .filter(|e| e["type"] == "Person")
        .map(|e| e["properties"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["A", "B"]);
    let w = warnings(&doc);
    assert!(
        w.iter()
            .any(|w| w.contains("cut off at line 4") && w.contains("1 unfinished record")),
        "{w:?}"
    );
    assert_eq!(doc["meta"]["partial"], true);
    spans_quote_source(&doc, text);
}

#[tokio::test]
async fn duplicate_key_keeps_and_quotes_only_the_last_value() {
    let text = r#"{"people": [{"name": "A", "age": 3, "age": 4}, {"name": "B", "age": 5}]}"#;
    let doc = read(text, "dup.json").await;
    let a = entities(&doc)
        .iter()
        .find(|e| e["properties"]["name"] == "A")
        .unwrap();
    assert_eq!(a["properties"]["age"], 4);
    let quotes: Vec<&str> = a["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["pointer"].as_str().is_some_and(|p| p.ends_with("/age")))
        .map(|p| p["evidence"].as_str().unwrap())
        .collect();
    assert_eq!(quotes, ["4"]);
    assert!(!a.to_string().contains("\"evidence\":\"3\""), "{a}");
    let w = warnings(&doc);
    assert!(
        w.iter().any(|w| w.contains("1 duplicate key overwritten")),
        "{w:?}"
    );
    spans_quote_source(&doc, text);
}

#[tokio::test]
async fn unreadable_declared_json_is_a_format_error_with_line_and_column() {
    let text = "{\n  \"a\": oops,\n  \"b\": 2\n}\n";
    let err = extract(text, "bad.json").await.unwrap_err();
    assert_eq!(err.status_code().as_u16(), 422, "{err}");
    let msg = err.to_string();
    assert!(msg.contains("line 2, column 8"), "{msg}");
    // An empty upload is refused before any parser, saying it is empty.
    let err = extract("  \n", "blank.jsonl").await.unwrap_err();
    assert!(err.to_string().contains("empty"), "{err}");
    // Comments alone hold no data either.
    let err = extract("// nothing yet\n", "blank.json").await.unwrap_err();
    assert_eq!(err.status_code().as_u16(), 422, "{err}");
    assert!(err.to_string().contains("empty file"), "{err}");
}

#[test]
fn cli_answers_broken_and_empty_json_with_their_cause() {
    let path = scratch("bad.json", "{\n  \"a\": oops\n}\n");
    let (code, out, err) = cli(&path);
    assert_ne!(code, Some(0));
    assert!(out.is_empty(), "{out}");
    assert!(
        err.contains("JSON format error at line 2, column 8"),
        "{err}"
    );
    assert!(!err.contains("--offline needs --schema"), "{err}");

    let path = scratch("empty.json", "");
    let (code, _, err) = cli(&path);
    assert_ne!(code, Some(0));
    assert!(err.contains("empty file"), "{err}");
}

#[tokio::test]
async fn clean_json_and_jsonl_get_no_warning() {
    let doc = read(
        "{\"name\": \"a\", \"n\": 1}\n{\"name\": \"b\", \"n\": 2}\n",
        "ok.jsonl",
    )
    .await;
    assert!(warnings(&doc).is_empty());
    assert!(doc["meta"].get("partial").is_none());
    let doc = read(
        r#"{"people": [{"name": "A", "url": "http://x"}]}"#,
        "ok.json",
    )
    .await;
    assert!(warnings(&doc).is_empty());
}

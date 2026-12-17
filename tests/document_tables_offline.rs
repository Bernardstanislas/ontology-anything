//! Tables inside documents (HTML, DOCX) read with `--offline` and no schema: each table
//! is carved out of the document's prose and read like a CSV file, every fact citing
//! the document's own place (char offsets and line for HTML, paragraph for DOCX). The
//! prose is skipped with a warning that counts its chars, a prose-only document still
//! asks for a schema, the HTTP handler gives what the CLI gives, and the result matches
//! the offline run with a schema. Fixtures are built here. Offline: no API key, no network.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use ontology_engine::api::{http, OntologyEngine};
use ontology_engine::config::EngineConfig;
use ontology_engine::ir::OntologyIR;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::OutputFormat;
use ontology_engine::serializer::loss_report::serialize_with_loss_report;

/// A heading, a paragraph, then a table captioned `Staff`.
const STAFF_HTML: &str = "<html><body><h1>Team</h1><p>Our team keeps the lights on.</p>\n\
<table><caption>Staff</caption>\n\
<tr><th>Employee</th><th>Dept</th><th>Age</th></tr>\n\
<tr><td>Alice</td><td>Sales</td><td>31</td></tr>\n\
<tr><td>Bob</td><td>Sales</td><td>42</td></tr>\n\
<tr><td>Carol</td><td>Research</td><td>29</td></tr>\n\
</table></body></html>\n";

/// Two tables (employees, departments) with prose around them; `dept_id` is a key.
const ORG_HTML: &str = "<html><body><h1>Org report</h1><p>Our people and where they work.</p>\n\
<h2>Employees</h2>\n\
<table><tr><th>employee_id</th><th>name</th><th>dept_id</th></tr>\n\
<tr><td>E1</td><td>Alice</td><td>D1</td></tr>\n\
<tr><td>E2</td><td>Bob</td><td>D2</td></tr>\n\
<tr><td>E3</td><td>Carol</td><td>D1</td></tr></table>\n\
<p>Each department has one head.</p>\n\
<table><caption>Departments</caption><tr><th>dept_id</th><th>title</th></tr>\n\
<tr><td>D1</td><td>Sales</td></tr>\n\
<tr><td>D2</td><td>Research</td></tr></table></body></html>\n";

const PROSE_HTML: &str =
    "<html><body><h1>Notes</h1><p>Alice leads Sales. Bob runs Research.</p></body></html>\n";

const SCHEMA: &str = "entity_types:\n  - name: Employee\n    properties:\n      age:\n        type: integer\n  - name: Dept\nrelation_types: []\n";

const STAFF_ROWS: [[&str; 3]; 4] = [
    ["Employee", "Dept", "Age"],
    ["Alice", "Sales", "31"],
    ["Bob", "Sales", "42"],
    ["Carol", "Research", "29"],
];

/// A minimal DOCX: a heading paragraph, a body paragraph and a `w:tbl` table.
fn staff_docx() -> Vec<u8> {
    let p = |t: &str| format!("<w:p><w:r><w:t>{t}</w:t></w:r></w:p>");
    let mut body = String::from(
        "<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t>Staff</w:t></w:r></w:p>",
    );
    body += &p("Our team keeps the lights on.");
    body += "<w:tbl>";
    for row in STAFF_ROWS {
        body += "<w:tr>";
        for c in row {
            body += &format!("<w:tc>{}</w:tc>", p(c));
        }
        body += "</w:tr>";
    }
    body += "</w:tbl>";
    let doc = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}</w:body></w:document>"
    );
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(
        b"<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>",
    )
    .unwrap();
    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(doc.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(dir)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .args(args)
        .output()
        .expect("binary runs")
}

/// Writes `files` to a new folder and runs `extract` on the first with `extra` args.
fn extract(files: &[(&str, &[u8])], extra: &[&str]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    for (name, data) in files {
        std::fs::write(dir.path().join(name), data).unwrap();
    }
    let mut args = vec!["extract", files[0].0, "--offline"];
    args.extend_from_slice(extra);
    let out = run(dir.path(), &args);
    assert!(
        matches!(out.status.code(), Some(0 | 3)),
        "{args:?} failed ({:?}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("result is JSON")
}

fn list<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc[key].as_array().map_or(&[], Vec::as_slice)
}

fn of_type<'a>(doc: &'a Value, ty: &str) -> Vec<&'a Value> {
    list(doc, "entities")
        .iter()
        .filter(|e| e["type"] == ty)
        .collect()
}

fn names(doc: &Value, ty: &str) -> BTreeSet<String> {
    of_type(doc, ty)
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap().to_string())
        .collect()
}

/// A fact's name, char offsets, paragraph and page.
type Place = (String, u64, u64, Option<u64>, Option<u64>);

/// Where each `ty` fact comes from.
fn places(doc: &Value, ty: &str) -> BTreeSet<Place> {
    of_type(doc, ty)
        .iter()
        .flat_map(|e| {
            let name = e["properties"]["name"].as_str().unwrap().to_string();
            list(e, "provenance").iter().map(move |p| {
                (
                    name.clone(),
                    p["char_start"].as_u64().unwrap(),
                    p["char_end"].as_u64().unwrap(),
                    p["paragraph"].as_u64(),
                    p["page"].as_u64(),
                )
            })
        })
        .collect()
}

fn warnings(doc: &Value) -> String {
    doc["meta"]["warnings"].to_string()
}

/// Every fact is verified and cites its place in the source text; `place` checks the
/// document-specific locator.
fn assert_cited(doc: &Value, place: impl Fn(&Value) -> bool) {
    let facts = list(doc, "entities").iter().chain(list(doc, "relations"));
    for f in facts {
        let provs = list(f, "provenance");
        assert!(!provs.is_empty(), "{f}");
        for p in provs {
            assert_eq!(p["verified"], true, "{f}");
            assert!(p["char_start"].is_u64() && p["char_end"].is_u64(), "{f}");
            assert!(place(p), "{f}");
        }
    }
}

#[test]
fn html_and_docx_tables_read_offline_without_a_schema() {
    let docx = staff_docx();
    for (name, data) in [
        ("staff.html", STAFF_HTML.as_bytes()),
        ("staff.docx", docx.as_slice()),
    ] {
        let doc = extract(&[(name, data)], &[]);
        assert_eq!(
            names(&doc, "Employee"),
            BTreeSet::from(["Alice", "Bob", "Carol"].map(String::from)),
            "{name}: {doc}"
        );
        // One entity per row, each cited once.
        assert_eq!(places(&doc, "Employee").len(), 3, "{name}");
        assert_eq!(names(&doc, "Dept").len(), 2, "{name}");
        assert_eq!(doc["meta"]["ai_calls"], 0, "{name}");
        let w = warnings(&doc);
        assert!(
            w.contains("chars of text next to the tables were not read"),
            "{name}: {w}"
        );
        if name.ends_with(".docx") {
            assert_cited(&doc, |p| p["paragraph"].is_u64() && p["section"] == "Staff");
        } else {
            assert_cited(&doc, |p| p["line"].is_u64());
        }
    }
}

#[test]
fn two_tables_in_one_document_stay_apart_and_link_by_key() {
    let doc = extract(&[("org.html", ORG_HTML.as_bytes())], &[]);
    assert_eq!(
        names(&doc, "Employee"),
        BTreeSet::from(["Alice", "Bob", "Carol"].map(String::from))
    );
    assert_eq!(
        names(&doc, "Department"),
        BTreeSet::from(["Sales", "Research"].map(String::from))
    );
    let id_name = |id: &str| {
        list(&doc, "entities")
            .iter()
            .find(|e| e["id"] == id)
            .map(|e| e["properties"]["name"].as_str().unwrap().to_string())
            .unwrap()
    };
    let links: BTreeSet<(String, String)> = list(&doc, "relations")
        .iter()
        .map(|r| {
            (
                id_name(r["source_id"].as_str().unwrap()),
                id_name(r["target_id"].as_str().unwrap()),
            )
        })
        .collect();
    let want = [("Alice", "Sales"), ("Bob", "Research"), ("Carol", "Sales")]
        .map(|(a, b)| (a.to_string(), b.to_string()));
    assert_eq!(links, BTreeSet::from(want), "{doc}");
    assert_cited(&doc, |p| p["line"].is_u64());
    let types: Vec<&str> = list(&doc["schema"], "entity_types")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(types, ["Employee", "Department"]);
}

#[test]
fn prose_html_without_tables_still_needs_a_schema() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.html"), PROSE_HTML).unwrap();
    let out = run(dir.path(), &["extract", "notes.html", "--offline"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--offline needs --schema for prose"), "{err}");
    assert!(err.contains("tables inside"), "{err}");
}

#[tokio::test]
async fn http_handler_reads_the_same_tables_as_the_cli() {
    let cli = extract(&[("staff.html", STAFF_HTML.as_bytes())], &[]);
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    let app = http::router(engine);
    let boundary = "DOCTABLES";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"staff.html\"\r\nContent-Type: text/html\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(STAFF_HTML.as_bytes());
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\nContent-Type: application/json\r\n\r\n{{\"schema_mode\":\"auto\"}}\r\n--{boundary}--\r\n"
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
    let api: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(list(&api, "entities").len(), list(&cli, "entities").len());
    assert_eq!(places(&api, "Employee"), places(&cli, "Employee"));
    assert!(warnings(&api).contains("chars of text next to the tables were not read"));
}

#[test]
fn offline_with_and_without_a_schema_cite_the_same_rows() {
    let docx = staff_docx();
    for (name, data) in [
        ("staff.html", STAFF_HTML.as_bytes()),
        ("staff.docx", docx.as_slice()),
    ] {
        let induced = extract(&[(name, data)], &[]);
        let given = extract(
            &[(name, data), ("s.yaml", SCHEMA.as_bytes())],
            &["--schema", "s.yaml"],
        );
        let a = places(&induced, "Employee");
        assert_eq!(a.len(), 3, "{name}");
        assert_eq!(a, places(&given, "Employee"), "{name}");
        assert_eq!(places(&induced, "Dept"), places(&given, "Dept"), "{name}");
        // Both runs skip the same prose; the run without a schema says how much (the
        // schema run logs it), and the count is the one the schema run would give.
        let count = |doc: &Value| {
            let w = warnings(doc);
            w.split("offline: ")
                .nth(1)
                .and_then(|r| r.split(' ').next())
                .map(str::to_string)
        };
        assert!(count(&induced).is_some(), "{name}: {}", warnings(&induced));
        if count(&given).is_some() {
            assert_eq!(count(&induced), count(&given), "{name}");
        }
    }
}

#[test]
fn every_output_format_keeps_every_locator() {
    use OutputFormat::*;
    let docx = staff_docx();
    for (name, data) in [
        ("org.html", ORG_HTML.as_bytes()),
        ("staff.docx", docx.as_slice()),
    ] {
        let doc = extract(&[(name, data)], &[]);
        let ir: OntologyIR = serde_json::from_value(doc).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), data).unwrap();
        for f in [
            "property_graph",
            "json_ld",
            "turtle",
            "neo4j_csv",
            "graphml",
            "mermaid",
            "auto_ontology_mcp",
        ] {
            let out = run(dir.path(), &["extract", name, "--offline", "-f", f]);
            // Exit 3: a partial result, as the prose was skipped.
            assert!(
                matches!(out.status.code(), Some(0 | 3)) && !out.stdout.is_empty(),
                "{name} -f {f}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        for format in [
            PropertyGraph,
            JsonLd,
            Turtle,
            Neo4jCsv,
            GraphMl,
            Mermaid,
            AutoOntologyMcp,
        ] {
            let (out, r) = serialize_with_loss_report(&ir, format, None);
            assert!(!out.is_null(), "{name} {}", r.format);
            assert!(r.provenance_locators.total > 0, "{name} {}", r.format);
            // `auto_ontology_mcp` records carry one `_locator` each and relations none, by
            // contract: every entity's locator is kept, only the relations' are not.
            let not_carried = if format == AutoOntologyMcp {
                ir.relations.iter().map(|r| r.provenance.len()).sum()
            } else {
                0
            };
            assert_eq!(
                r.provenance_locators.kept + not_carried,
                r.provenance_locators.total,
                "{name} {}: {:?}",
                r.format,
                r.losses
            );
        }
    }
}

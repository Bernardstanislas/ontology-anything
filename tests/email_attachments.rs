//! E-mail attachments are read, not just named: a CSV attached to a `.eml`, an mbox
//! message, a forwarded `message/rfc822` or an Outlook `.msg` becomes facts whose `file`
//! is `<mail>/<attachment>` and whose lines are the CSV's own. A single `.eml` or `.msg`
//! makes the same graph as the same message in an mbox, with no model call, and every
//! person cites the `From`, `To` or `Cc` header line that names them. Fixtures are built
//! here in memory; offline, no API key.
#![cfg(feature = "documents")]

#[path = "../crates/oa-convert/tests/fixtures/mod.rs"]
mod fixtures;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use base64::Engine;
use serde_json::Value;

use ontology_engine::api::OntologyEngine;
use ontology_engine::cli::{content_type_for, reads_without_model};
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OutputFormat};

const CSV: &str = "order_id,customer,item,qty\nO-1001,Acme Corp,Bolt,40\nO-1002,Globex,Nut,15\n";

fn b64(data: &[u8]) -> String {
    let s = base64::engine::general_purpose::STANDARD.encode(data);
    // Wrapped at 76 columns, as mail clients write it.
    s.as_bytes()
        .chunks(76)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A sales mail: `To` on line 2, a folded `Cc` from line 3, and `parts` after the body.
fn mail(subject: &str, id: &str, parts: &str) -> String {
    format!(
        "From: Alice Park <alice@acme.example>\n\
To: Bob Lee <bob@globex.example>\n\
Cc: Carol Diaz <carol@acme.example>,\n\x20Dan Kim <dan@acme.example>\n\
Subject: {subject}\n\
Date: Mon, 14 Dec 2026 09:00:00 +0000\n\
Message-ID: <{id}>\n\
MIME-Version: 1.0\n\
Content-Type: multipart/mixed; boundary=\"b-{id}\"\n\
\n\
--b-{id}\n\
Content-Type: text/plain; charset=utf-8\n\
\n\
Orders for Q1 are attached.\n\
{parts}--b-{id}--\n"
    )
}

fn csv_part(id: &str, name: &str, body: &str) -> String {
    format!(
        "--b-{id}\n\
Content-Type: text/csv; name=\"{name}\"\n\
Content-Disposition: attachment; filename=\"{name}\"\n\
Content-Transfer-Encoding: base64\n\
\n\
{}\n",
        b64(body.as_bytes())
    )
}

fn forward_part(id: &str, name: &str, inner: &str) -> String {
    format!(
        "--b-{id}\n\
Content-Type: message/rfc822\n\
Content-Disposition: attachment; filename=\"{name}\"\n\
\n\
{inner}"
    )
}

fn deal() -> String {
    mail(
        "Q1 orders",
        "deal-1",
        &csv_part("deal-1", "orders.csv", CSV),
    )
}

fn engine() -> Arc<OntologyEngine> {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    engine
}

async fn extract(data: &[u8], name: &str) -> Value {
    let ct = content_type_for(Path::new(name));
    engine()
        .extract_sync(
            data,
            name.to_string(),
            ct.map(str::to_string),
            ExtractionOptions {
                output_format: OutputFormat::PropertyGraph,
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn arr<'a>(doc: &'a Value, key: &str) -> &'a Vec<Value> {
    doc[key].as_array().unwrap()
}

fn name(e: &Value) -> &str {
    e["properties"]["name"].as_str().unwrap_or("")
}

fn entity<'a>(doc: &'a Value, ty: &str, n: &str) -> &'a Value {
    arr(doc, "entities")
        .iter()
        .find(|e| e["type"] == ty && name(e) == n)
        .unwrap_or_else(|| panic!("no {ty} {n}: {}", doc["entities"]))
}

/// Entities whose provenance names `file`.
fn from_file<'a>(doc: &'a Value, file: &str) -> Vec<&'a Value> {
    arr(doc, "entities")
        .iter()
        .filter(|e| arr(e, "provenance").iter().any(|p| p["file"] == file))
        .collect()
}

/// The row entity read from `file` whose cited text names `key`, and its line.
fn row_line(doc: &Value, file: &str, key: &str) -> u64 {
    let rows = from_file(doc, file);
    let row = rows
        .iter()
        .find(|e| e.to_string().contains(key))
        .unwrap_or_else(|| panic!("no row {key} from {file}: {rows:?}"));
    arr(row, "provenance")
        .iter()
        .find(|p| p["file"] == file)
        .and_then(|p| p["line"].as_u64())
        .unwrap_or_else(|| panic!("row {key} has no line: {row}"))
}

/// `(type, name)` of every entity and `(type, source, target)` of every relation.
type Shape = (
    BTreeSet<(String, String)>,
    BTreeSet<(String, String, String)>,
);

/// The graph without ids, lines or files, to compare two readings of one message.
fn shape(doc: &Value) -> Shape {
    let by_id = |id: &Value| {
        arr(doc, "entities")
            .iter()
            .find(|e| e["id"] == *id)
            .map(|e| format!("{}:{}", e["type"].as_str().unwrap(), name(e)))
            .unwrap_or_else(|| format!("dangling {id}"))
    };
    let ents = arr(doc, "entities")
        .iter()
        .map(|e| (e["type"].as_str().unwrap().to_string(), name(e).to_string()))
        .collect();
    let rels = arr(doc, "relations")
        .iter()
        .map(|r| {
            (
                r["type"].as_str().unwrap().to_string(),
                by_id(&r["source_id"]),
                by_id(&r["target_id"]),
            )
        })
        .collect();
    (ents, rels)
}

fn relation<'a>(doc: &'a Value, ty: &str, from: &str, to: &str) -> &'a Value {
    let id = |n: &str| {
        arr(doc, "entities")
            .iter()
            .find(|e| name(e) == n)
            .unwrap_or_else(|| panic!("no entity {n}"))["id"]
            .clone()
    };
    let (s, t) = (id(from), id(to));
    arr(doc, "relations")
        .iter()
        .find(|r| r["type"] == ty && r["source_id"] == s && r["target_id"] == t)
        .unwrap_or_else(|| panic!("no {ty} {from} -> {to}: {}", doc["relations"]))
}

fn assert_deterministic(doc: &Value, what: &str) {
    assert_eq!(doc["meta"]["ai_calls"], 0, "{what}: {}", doc["meta"]);
    assert_eq!(
        doc["meta"]["route"], "deterministic",
        "{what}: {}",
        doc["meta"]
    );
}

#[tokio::test]
async fn eml_csv_attachment_becomes_rows_with_the_csv_lines() {
    let doc = extract(deal().as_bytes(), "deal.eml").await;
    assert_deterministic(&doc, "deal.eml");
    // CSV lines: the header is line 1, O-1001 line 2, O-1002 line 3.
    assert_eq!(row_line(&doc, "deal.eml/orders.csv", "O-1001"), 2);
    assert_eq!(row_line(&doc, "deal.eml/orders.csv", "O-1002"), 3);
    // The message graph, read without a model.
    for (ty, n) in [
        ("Person", "Alice Park"),
        ("Person", "Bob Lee"),
        ("Person", "Carol Diaz"),
        ("Person", "Dan Kim"),
        ("Email", "Q1 orders"),
        ("Document", "orders.csv"),
    ] {
        entity(&doc, ty, n);
    }
    relation(&doc, "SENT", "Alice Park", "Q1 orders");
    relation(&doc, "SENT_TO", "Q1 orders", "Bob Lee");
    relation(&doc, "CC", "Q1 orders", "Dan Kim");
    relation(&doc, "HAS_ATTACHMENT", "Q1 orders", "orders.csv");
    // Every fact read from the attachment hangs off its Document node.
    let doc_id = &entity(&doc, "Document", "orders.csv")["id"];
    let rows = from_file(&doc, "deal.eml/orders.csv");
    assert!(rows.len() >= 2, "{rows:?}");
    for row in rows {
        assert!(
            arr(&doc, "relations")
                .iter()
                .any(|r| r["type"] == "CONTAINS"
                    && r["source_id"] == *doc_id
                    && r["target_id"] == row["id"]),
            "{} is not linked to orders.csv",
            row["id"]
        );
    }
}

#[tokio::test]
async fn eml_and_mbox_make_the_same_graph() {
    let eml = deal();
    let mbox = format!("From alice@acme.example Mon Dec 14 09:00:00 2026\n{eml}\n");
    let a = extract(eml.as_bytes(), "deal.eml").await;
    let b = extract(mbox.as_bytes(), "deal.mbox").await;
    assert_deterministic(&b, "deal.mbox");
    let (ea, ra) = shape(&a);
    let (eb, rb) = shape(&b);
    assert_eq!(ea, eb);
    assert_eq!(ra, rb);
    for ty in ["SENT", "SENT_TO", "CC", "HAS_ATTACHMENT", "CONTAINS"] {
        assert!(ra.iter().any(|(t, _, _)| t == ty), "{ty} missing: {ra:?}");
    }
    assert_eq!(row_line(&b, "deal.mbox/orders.csv", "O-1001"), 2);
}

#[tokio::test]
async fn people_cite_their_to_and_cc_header_lines() {
    let eml = deal();
    let mbox = format!("From alice@acme.example Mon Dec 14 09:00:00 2026\n{eml}");
    // In the mbox, the envelope line shifts every header down by one.
    for (data, file, shift) in [(eml.clone(), "deal.eml", 0), (mbox, "deal.mbox", 1)] {
        let doc = extract(data.as_bytes(), file).await;
        let cite = |v: &Value| -> (u64, String) {
            let p = &arr(v, "provenance")[0];
            (
                p["line"].as_u64().unwrap_or(0),
                p["evidence"].as_str().unwrap_or("").to_string(),
            )
        };
        let lines = data.lines().collect::<Vec<_>>();
        let (from_l, to_l, cc_l) = (1 + shift, 2 + shift, 3 + shift);
        assert!(lines[from_l as usize - 1].starts_with("From: Alice"));
        assert!(lines[to_l as usize - 1].starts_with("To: Bob Lee"));
        assert!(lines[cc_l as usize - 1].starts_with("Cc: Carol"));

        let (l, q) = cite(entity(&doc, "Person", "Alice Park"));
        assert_eq!(
            (l, q.as_str()),
            (from_l, "From: Alice Park <alice@acme.example>"),
            "{file}"
        );
        let (l, q) = cite(entity(&doc, "Person", "Bob Lee"));
        assert_eq!(
            (l, q.as_str()),
            (to_l, "To: Bob Lee <bob@globex.example>"),
            "{file}"
        );
        // Dan is on the folded line after `Cc:`; the fact points at the header's first line.
        for who in ["Carol Diaz", "Dan Kim"] {
            let (l, q) = cite(entity(&doc, "Person", who));
            assert_eq!(l, cc_l, "{file} {who}");
            assert!(
                q.starts_with("Cc: Carol Diaz") && q.contains(who),
                "{file}: {q}"
            );
        }
        let (l, _) = cite(relation(&doc, "SENT_TO", "Q1 orders", "Bob Lee"));
        assert_eq!(l, to_l, "{file}");
        let (l, _) = cite(relation(&doc, "CC", "Q1 orders", "Dan Kim"));
        assert_eq!(l, cc_l, "{file}");
        let p = &arr(entity(&doc, "Person", "Bob Lee"), "provenance")[0];
        assert_eq!(p["file"], file);
    }
}

#[tokio::test]
async fn forwarded_mail_attachments_are_read_and_deep_nesting_is_refused() {
    let inner = mail(
        "Globex order",
        "fwd-1",
        &csv_part("fwd-1", "orders.csv", CSV),
    );
    let outer = mail(
        "Fwd: Globex order",
        "out-1",
        &forward_part("out-1", "globex.eml", &inner),
    );
    let doc = extract(outer.as_bytes(), "fwd.eml").await;
    assert_deterministic(&doc, "fwd.eml");
    assert_eq!(row_line(&doc, "fwd.eml/globex.eml/orders.csv", "O-1002"), 3);
    relation(&doc, "HAS_ATTACHMENT", "Fwd: Globex order", "globex.eml");
    relation(&doc, "HAS_ATTACHMENT", "Globex order", "orders.csv");
    relation(&doc, "CONTAINS", "globex.eml", "Globex order");

    // Four messages deep: the archive limit (3 levels) stops the innermost one.
    let mut m = mail("Level 3", "l3", &csv_part("l3", "deep.csv", CSV));
    for level in (0..3).rev() {
        let id = format!("l{level}");
        m = mail(
            &format!("Level {level}"),
            &id,
            &forward_part(&id, &format!("level{}.eml", level + 1), &m),
        );
    }
    let doc = extract(m.as_bytes(), "chain.eml").await;
    assert_deterministic(&doc, "chain.eml");
    let warnings = doc["meta"]["warnings"].to_string();
    assert!(
        warnings.contains("chain.eml/level1.eml/level2.eml/level3.eml")
            && warnings.contains("nested deeper than 3 levels"),
        "{warnings}"
    );
    assert_eq!(doc["meta"]["partial"], true);
    // The outer messages keep their facts; nothing of the refused one is read.
    for n in ["Level 0", "Level 1", "Level 2"] {
        entity(&doc, "Email", n);
    }
    relation(&doc, "SENT_TO", "Level 0", "Bob Lee");
    assert!(
        !doc.to_string().contains("Level 3\""),
        "{}",
        doc["entities"]
    );
    assert!(from_file(&doc, "chain.eml/level1.eml/level2.eml/level3.eml/deep.csv").is_empty());
}

#[tokio::test]
async fn broken_attachments_leave_warnings_not_panics() {
    let id = "bad-1";
    let parts = format!(
        "--b-{id}\n\
Content-Type: text/csv; name=\"broken.csv\"\n\
Content-Disposition: attachment; filename=\"broken.csv\"\n\
Content-Transfer-Encoding: base64\n\
\n\
!!!this is not base64###\n\
--b-{id}\n\
Content-Type: multipart/mixed\n\
\n\
no boundary here\n\
--b-{id}\n\
Content-Type: multipart/related; boundary=\"missing\"\n\
\n\
the boundary never appears\n\
{}",
        csv_part(id, "orders.csv", CSV)
    );
    let raw = mail("Broken", id, &parts);
    let doc = extract(raw.as_bytes(), "broken.eml").await;
    assert_deterministic(&doc, "broken.eml");
    let warnings = doc["meta"]["warnings"].to_string();
    for needle in ["broken.csv", "base64", "no boundary", "\\\"missing\\\""] {
        assert!(warnings.contains(needle), "{needle} not in {warnings}");
    }
    // The unreadable attachment keeps its name node; the good one is still read.
    relation(&doc, "HAS_ATTACHMENT", "Broken", "broken.csv");
    assert!(from_file(&doc, "broken.eml/broken.csv").len() <= 1);
    assert_eq!(row_line(&doc, "broken.eml/orders.csv", "O-1001"), 2);
    entity(&doc, "Person", "Dan Kim");

    // A message whose only multipart has no boundary at all still gives its headers.
    let bare = "From: Alice Park <alice@acme.example>\nTo: Bob Lee <bob@globex.example>\nSubject: Bare\nContent-Type: multipart/mixed\n\n--x\nContent-Type: text/csv\n\na,b\n";
    let doc = extract(bare.as_bytes(), "bare.eml").await;
    assert_deterministic(&doc, "bare.eml");
    relation(&doc, "SENT_TO", "Bare", "Bob Lee");
    assert!(doc["meta"]["warnings"].to_string().contains("no boundary"));
}

#[tokio::test]
async fn outlook_msg_attachments_are_read_like_eml() {
    let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let at = "__attach_version1.0_#00000000/";
    let data = fixtures::msg(&fixtures::MsgSpec {
        subject: Some("Q1 orders"),
        from: Some(("Alice Park", "alice@acme.example")),
        recipients: &[
            ("Bob Lee", "bob@globex.example", 1),
            ("Dan Kim", "dan@acme.example", 2),
        ],
        body: Some("Orders for Q1 are attached."),
        html: None,
        attachments: &[],
        sent_unix: None,
        string8: false,
        codepage: None,
        extra: vec![
            (format!("{at}__properties_version1.0"), vec![0u8; 8]),
            (format!("{at}__substg1.0_3707001F"), utf16("orders.csv")),
            (format!("{at}__substg1.0_37010102"), CSV.as_bytes().to_vec()),
        ],
    });
    let doc = extract(&data, "quote.msg").await;
    assert_deterministic(&doc, "quote.msg");
    assert_eq!(row_line(&doc, "quote.msg/orders.csv", "O-1001"), 2);
    relation(&doc, "SENT", "Alice Park", "Q1 orders");
    relation(&doc, "SENT_TO", "Q1 orders", "Bob Lee");
    relation(&doc, "CC", "Q1 orders", "Dan Kim");
    relation(&doc, "HAS_ATTACHMENT", "Q1 orders", "orders.csv");
    let p = &arr(entity(&doc, "Person", "Dan Kim"), "provenance")[0];
    assert_eq!(p["section"], "headers");
    assert_eq!(p["evidence"], "Cc: Dan Kim <dan@acme.example>");
}

#[test]
fn offline_cli_reads_a_single_eml_without_a_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deal.eml");
    std::fs::write(&path, deal()).unwrap();
    assert!(reads_without_model(&path));
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .args(["extract", path.to_str().unwrap(), "--offline"])
        .output()
        .unwrap();
    // Exit status 3: a partial result is written, since the body prose is not read
    // offline, as with the prose files of a ZIP.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("deal.eml: prose not read"), "{stderr}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_deterministic(&doc, "cli deal.eml");
    assert_eq!(row_line(&doc, "deal.eml/orders.csv", "O-1001"), 2);
    entity(&doc, "Person", "Bob Lee");
}

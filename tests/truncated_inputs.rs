//! Files cut short (a download that stopped, an attachment trimmed to a mail size limit)
//! are read up to their last complete record: an XLSX, DOCX or ZIP without its central
//! directory is read from its local headers, a `.csv.gz` or `.jsonl.zst` without its end
//! keeps the rows that decompressed whole. The half record at the cut is never read, every
//! fact kept is verified against the original rows, and `meta.warnings` says what the cut
//! lost in every output format. With nothing complete before the cut, the error names the
//! cause; `--reject-damaged` refuses damaged files. Fixtures are built here in memory;
//! offline, no API key.
#![cfg(feature = "documents")]

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::{EngineConfig, PreprocessingConfig};
use ontology_engine::preprocess::preprocess_parts_named;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::ExtractionOptions;

const DEPARTMENTS: [&str; 7] = [
    "Finance",
    "Legal",
    "Marketing",
    "Operations",
    "Research",
    "Sales",
    "Support",
];

/// The rows of the employee table, header first. Every value is unique to its row, so a
/// half value cannot pass for another row's whole one.
fn employee_rows(n: usize) -> Vec<Vec<String>> {
    let mut rows = vec![vec![
        "employee_id".to_string(),
        "full_name".to_string(),
        "department".to_string(),
        "salary".to_string(),
    ]];
    for i in 1..=n {
        rows.push(vec![
            format!("EMP{i:05}"),
            format!("Worker{i:05} Quillfeather"),
            DEPARTMENTS[i % DEPARTMENTS.len()].to_string(),
            format!("{}", 40_000 + i * 37),
        ]);
    }
    rows
}

fn zip_of(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for (name, body) in parts {
        z.start_file(*name, opts).unwrap();
        z.write_all(body).unwrap();
    }
    z.finish().unwrap().into_inner()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn col(i: usize) -> char {
    (b'A' + i as u8) as char
}

/// A minimal XLSX: content types, package and workbook relationships, a workbook and one
/// sheet of inline-string rows (the sheet last, as spreadsheet writers lay it out).
fn xlsx(rows: &[Vec<String>]) -> Vec<u8> {
    let mut sheet = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>",
    );
    for (r, row) in rows.iter().enumerate() {
        sheet += &format!("<row r=\"{}\">", r + 1);
        for (c, v) in row.iter().enumerate() {
            sheet += &format!(
                "<c r=\"{}{}\" t=\"inlineStr\"><is><t>{}</t></is></c>",
                col(c),
                r + 1,
                esc(v)
            );
        }
        sheet += "</row>";
    }
    sheet += "</sheetData></worksheet>";
    zip_of(&[
        ("[Content_Types].xml", b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/></Types>"),
        ("_rels/.rels", b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>"),
        ("xl/workbook.xml", b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets><sheet name=\"Staff\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>"),
        ("xl/_rels/workbook.xml.rels", b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/></Relationships>"),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ])
}

/// A minimal DOCX: the rows as a `w:tbl` table.
fn docx(rows: &[Vec<String>]) -> Vec<u8> {
    let p = |t: &str| format!("<w:p><w:r><w:t>{}</w:t></w:r></w:p>", esc(t));
    let mut body = String::from("<w:tbl>");
    for row in rows {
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
    zip_of(&[
        ("[Content_Types].xml", b"<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>"),
        ("word/document.xml", doc.as_bytes()),
    ])
}

fn csv_text(rows: &[Vec<String>]) -> String {
    rows.iter().map(|r| r.join(",") + "\n").collect()
}

/// Three CSV files of different people (`a.csv`, `b.csv`, `c.csv`) in one ZIP.
fn three_csv(n: usize) -> Vec<(String, String)> {
    ["a", "b", "c"]
        .iter()
        .map(|t| {
            let mut s = String::from("person_id,display_name,office\n");
            for i in 1..=n {
                s.push_str(&format!(
                    "{}{i:04},Member{i:04} of {t},Office{:02}\n",
                    t.to_uppercase(),
                    i % 9
                ));
            }
            (format!("{t}.csv"), s)
        })
        .collect()
}

fn gz(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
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

/// Runs `extract <name> --offline <extra>` on `data` written to a new folder.
fn extract_raw(name: &str, data: &[u8], extra: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(name), data).unwrap();
    let mut args = vec!["extract", name, "--offline"];
    args.extend_from_slice(extra);
    run(dir.path(), &args)
}

/// The property graph of `data`; the run must exit 0.
fn extract(name: &str, data: &[u8]) -> Value {
    let out = extract_raw(name, data, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{name} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("result is JSON")
}

fn entities(doc: &Value) -> &Vec<Value> {
    doc["entities"].as_array().expect("entities")
}

fn relations(doc: &Value) -> &Vec<Value> {
    doc["relations"].as_array().expect("relations")
}

fn warnings(doc: &Value) -> String {
    doc["meta"]["warnings"].to_string()
}

/// Every fact is verified and its evidence is text of one original row.
fn assert_grounded(doc: &Value, rows: &[Vec<String>], what: &str) {
    let lines: Vec<String> = rows.iter().map(|r| r.join(",")).collect();
    let cells: Vec<&str> = rows.iter().flatten().map(String::as_str).collect();
    for fact in entities(doc).iter().chain(relations(doc)) {
        let prov = fact["provenance"].as_array().expect("provenance");
        assert!(!prov.is_empty(), "{what}: fact without provenance: {fact}");
        for p in prov {
            assert_eq!(p["verified"], Value::Bool(true), "{what}: unverified {p}");
            if let Some(ev) = p["evidence"].as_str() {
                let ev = ev.replace(" | ", ",");
                assert!(
                    lines.iter().any(|l| l.contains(ev.trim()))
                        || cells.iter().any(|c| c.contains(ev.trim())),
                    "{what}: evidence not in any original row: {ev:?}"
                );
            }
        }
    }
    // No property holds part of a value: every string value is a whole original cell.
    for e in entities(doc) {
        for (k, v) in e["properties"].as_object().into_iter().flatten() {
            if let Some(s) = v.as_str() {
                assert!(
                    cells.contains(&s) || !cells.iter().any(|c| c.starts_with(s) && *c != s),
                    "{what}: {k} holds a half value {s:?}"
                );
            }
        }
    }
}

/// Entities that are rows of the table (they carry `key`, e.g. `employee_id`).
fn row_entities(doc: &Value, key: &str) -> usize {
    entities(doc)
        .iter()
        .filter(|e| e["properties"][key].is_string())
        .count()
}

/// The intact files' counts, fixed: a change that reads whole files differently fails.
const XLSX_ENTITIES: usize = 407;
const XLSX_RELATIONS: usize = 400;
const DOCX_ENTITIES: usize = 407;

#[test]
fn intact_files_read_as_before() {
    let rows = employee_rows(400);
    let doc = extract("staff.xlsx", &xlsx(&rows));
    assert_eq!(entities(&doc).len(), XLSX_ENTITIES);
    assert_eq!(relations(&doc).len(), XLSX_RELATIONS);
    assert!(!warnings(&doc).contains("truncated") && !warnings(&doc).contains("central directory"));

    let rows = employee_rows(400);
    let doc = extract("staff.docx", &docx(&rows));
    assert_eq!(entities(&doc).len(), DOCX_ENTITIES, "{}", warnings(&doc));
    assert!(!warnings(&doc).contains("central directory"));

    let files = three_csv(120);
    let parts: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_bytes()))
        .collect();
    let doc = extract("people.zip", &zip_of(&parts));
    assert_eq!(entities(&doc).len(), 3 * 120 + 9);
    assert!(!warnings(&doc).contains("central directory"));

    let doc = extract(
        "staff.csv.gz",
        &gz(csv_text(&employee_rows(2000)).as_bytes()),
    );
    assert_eq!(entities(&doc).len(), 2007);
    assert_eq!(relations(&doc).len(), 2000);
    assert!(!warnings(&doc).contains("truncated"));
}

#[test]
fn a_cut_xlsx_keeps_its_complete_rows() {
    let rows = employee_rows(400);
    let whole = xlsx(&rows);
    let n = whole.len();
    for (what, cut) in [
        ("last 30 bytes cut", n - 30),
        ("cut at 2/3", n * 2 / 3),
        ("cut at 1/3", n / 3),
    ] {
        let doc = extract("staff.xlsx", &whole[..cut]);
        let ents = entities(&doc).len();
        assert!(
            (1..=XLSX_ENTITIES).contains(&ents),
            "{what}: {ents} entities"
        );
        assert_grounded(&doc, &rows, what);
        let w = warnings(&doc);
        assert!(
            w.contains("central directory") && w.contains("staff.xlsx"),
            "{what}: {w}"
        );
        assert_ne!(doc["meta"]["partial"], Value::Bool(true), "{what}");
    }
    // With only the end cut, every row is still there.
    let doc = extract("staff.xlsx", &whole[..n - 30]);
    assert_eq!(entities(&doc).len(), XLSX_ENTITIES);
    assert_eq!(relations(&doc).len(), XLSX_RELATIONS);
    // Cut inside the sheet: fewer rows, each whole.
    let doc = extract("staff.xlsx", &whole[..n * 2 / 3]);
    let people = row_entities(&doc, "employee_id");
    assert!(people > 0 && people < 400, "{people}");
}

#[test]
fn a_cut_docx_keeps_its_complete_table_rows() {
    let rows = employee_rows(400);
    let whole = docx(&rows);
    let n = whole.len();
    for (what, cut) in [
        ("last 30 bytes cut", n - 30),
        ("cut at 2/3", n * 2 / 3),
        ("cut at 1/3", n / 3),
    ] {
        let doc = extract("staff.docx", &whole[..cut]);
        let ents = entities(&doc).len();
        assert!(
            (1..=DOCX_ENTITIES).contains(&ents),
            "{what}: {ents} entities"
        );
        assert_grounded(&doc, &rows, what);
        let w = warnings(&doc);
        assert!(w.contains("central directory"), "{what}: {w}");
    }
}

#[test]
fn a_cut_zip_keeps_the_files_before_the_cut_whole() {
    let files = three_csv(120);
    let parts: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_bytes()))
        .collect();
    let whole = zip_of(&parts);
    let per_file = |doc: &Value| -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for e in entities(doc) {
            if let Some(f) = e["provenance"][0]["file"].as_str() {
                let name = e["properties"]["name"].as_str().unwrap_or("");
                if name.contains("Member") || name.len() == 5 {
                    *m.entry(f.to_string()).or_default() += 1;
                }
            }
        }
        m
    };
    let full = per_file(&extract("people.zip", &whole));
    let n = whole.len();
    let doc = extract("people.zip", &whole[..n * 2 / 3]);
    let got = per_file(&doc);
    assert_eq!(got.get("a.csv"), full.get("a.csv"), "{got:?} vs {full:?}");
    assert_eq!(got.get("b.csv"), full.get("b.csv"), "{got:?} vs {full:?}");
    assert!(
        got.get("c.csv").copied().unwrap_or(0) < full["c.csv"],
        "{got:?}"
    );
    let mut rows: Vec<Vec<String>> = Vec::new();
    for (_, body) in &files {
        rows.extend(
            body.lines()
                .map(|l| l.split(',').map(str::to_string).collect()),
        );
    }
    assert_grounded(&doc, &rows, "zip cut at 2/3");
    let w = warnings(&doc);
    assert!(
        w.contains("central directory") && w.contains("recovered 2"),
        "{w}"
    );
    // The last 30 bytes cut: all three files, whole.
    let doc = extract("people.zip", &whole[..n - 30]);
    assert_eq!(per_file(&doc), full);
}

/// The half line at the end of a decompressed cut, if the cut is inside a line.
fn half_line(cut: &[u8]) -> String {
    let limits = oa_convert::archive::ZipLimits::default();
    let d = oa_convert::compressed::decompress(
        cut,
        &limits,
        &mut oa_convert::archive::Budget::new(&limits),
    )
    .unwrap();
    assert!(d.truncated);
    let text = String::from_utf8_lossy(&d.data).into_owned();
    text.rsplit('\n').next().unwrap_or("").to_string()
}

#[test]
fn a_cut_csv_gz_keeps_whole_rows_only() {
    let rows = employee_rows(2000);
    let text = csv_text(&rows);
    let packed = gz(text.as_bytes());
    let cut = &packed[..packed.len() / 2];
    let half = half_line(cut);
    let out = extract_raw("t.csv.gz", cut, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = String::from_utf8_lossy(&out.stdout).into_owned();
    let doc: Value = serde_json::from_str(&body).unwrap();
    assert_grounded(&doc, &rows, "csv.gz");
    let people = row_entities(&doc, "employee_id");
    assert!(people > 100 && people < 2000, "{people}");
    // Exactly the complete lines before the cut, less the header.
    let limits = oa_convert::archive::ZipLimits::default();
    let d = oa_convert::compressed::decompress(
        cut,
        &limits,
        &mut oa_convert::archive::Budget::new(&limits),
    )
    .unwrap();
    let complete = d.data.iter().filter(|&&b| b == b'\n').count() - 1;
    assert_eq!(people, complete);
    // Not one value of the half row is in the output: its id and name are its own
    // (the department is shared with whole rows, so it says nothing).
    for v in half
        .split(',')
        .filter(|v| v.starts_with("EMP") || v.starts_with("Worker"))
    {
        assert!(
            !body.contains(&format!("\"{v}\"")),
            "half value {v:?} leaked"
        );
    }
    let next_id = format!("EMP{:05}", complete + 1);
    assert!(
        !body.contains(&format!("\"{next_id}\"")),
        "half row {next_id} read"
    );
    let w = warnings(&doc);
    assert!(
        w.contains("gzip stream truncated") && w.contains("t.csv.gz"),
        "{w}"
    );
}

#[test]
fn a_cut_jsonl_zst_keeps_whole_lines_only() {
    let mut text = String::new();
    let mut rows = vec![vec![
        "id".to_string(),
        "name".to_string(),
        "team".to_string(),
    ]];
    for i in 1..=20000 {
        let r = vec![
            format!("EVT{i:05}"),
            format!("Speaker{i:05} Larkspur"),
            DEPARTMENTS[i % 7].to_string(),
        ];
        text.push_str(&format!(
            "{{\"id\":\"{}\",\"name\":\"{}\",\"team\":\"{}\"}}\n",
            r[0], r[1], r[2]
        ));
        rows.push(r);
    }
    let packed = zstd::encode_all(text.as_bytes(), 3).unwrap();
    let cut = &packed[..packed.len() / 2];
    let half = half_line(cut);
    let out = extract_raw("events.jsonl.zst", cut, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body = String::from_utf8_lossy(&out.stdout).into_owned();
    let doc: Value = serde_json::from_str(&body).unwrap();
    assert!(entities(&doc).len() > 100, "{}", entities(&doc).len());
    for e in entities(&doc) {
        for p in e["provenance"].as_array().unwrap() {
            assert_eq!(p["verified"], Value::Bool(true));
        }
    }
    // The half line's values, whole or cut, are in no output.
    for piece in half
        .split('"')
        .filter(|p| p.len() > 3 && p.chars().any(char::is_alphanumeric))
    {
        if !rows.iter().flatten().any(|c| c == piece)
            || piece.starts_with("EVT")
            || piece.starts_with("Speaker")
        {
            assert!(
                !body.contains(&format!("\"{piece}\"")),
                "half value {piece:?} leaked"
            );
        }
    }
    assert!(
        warnings(&doc).contains("zstd stream truncated"),
        "{}",
        warnings(&doc)
    );
}

#[test]
fn nothing_complete_before_the_cut_says_so() {
    let packed = gz(csv_text(&employee_rows(2000)).as_bytes());
    let out = extract_raw("t.csv.gz", &packed[..20], &[]);
    assert_ne!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("t.csv.gz: gzip stream is truncated at byte 20; nothing complete to read"),
        "{err}"
    );
    assert!(!err.contains("needs --schema for prose"), "{err}");
    // An XLSX cut inside its first part.
    let out = extract_raw("staff.xlsx", &xlsx(&employee_rows(400))[..60], &[]);
    assert_ne!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "staff.xlsx: zip central directory is missing at byte 60; nothing complete to read"
        ),
        "{err}"
    );
    assert!(!err.contains("needs --schema for prose"), "{err}");
}

#[test]
fn reject_damaged_refuses_a_cut_file() {
    let rows = employee_rows(400);
    let whole = xlsx(&rows);
    let out = extract_raw(
        "staff.xlsx",
        &whole[..whole.len() / 2],
        &["--reject-damaged"],
    );
    assert_ne!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("staff.xlsx: zip central directory is missing"),
        "{err}"
    );
    // A whole file is read as usual with the flag on.
    let out = extract_raw("staff.xlsx", &whole, &["--reject-damaged"]);
    assert_eq!(out.status.code(), Some(0));
    // The gzip cut the same way.
    let packed = gz(csv_text(&rows).as_bytes());
    let out = extract_raw(
        "t.csv.gz",
        &packed[..packed.len() / 2],
        &["--reject-damaged"],
    );
    assert_ne!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("gzip stream is truncated"));
}

#[tokio::test]
async fn http_and_grpc_options_take_reject_damaged() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    let whole = xlsx(&employee_rows(50));
    let cut = &whole[..whole.len() - 30];
    // HTTP and gRPC both read their options from this JSON.
    let strict = ExtractionOptions::parse(r#"{"reject_damaged": true}"#).unwrap();
    assert!(strict.reject_damaged);
    let ct = Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string());
    let err = engine
        .extract_sync(cut, "staff.xlsx".into(), ct.clone(), strict)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("central directory is missing"), "{err}");
    let lenient = ExtractionOptions::parse("{}").unwrap();
    let doc = engine
        .extract_sync(cut, "staff.xlsx".into(), ct, lenient)
        .await
        .unwrap();
    assert!(warnings(&doc).contains("central directory"));
}

#[test]
fn every_output_format_says_what_the_cut_lost() {
    let whole = xlsx(&employee_rows(40));
    let cut = &whole[..whole.len() - 30];
    for format in [
        "property_graph",
        "json_ld",
        "auto_ontology_mcp",
        "turtle",
        "neo4j_csv",
        "graphml",
        "mermaid",
    ] {
        let out = extract_raw("staff.xlsx", cut, &["-f", format]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{format}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let body = String::from_utf8_lossy(&out.stdout);
        assert!(
            body.contains("zip central directory missing"),
            "{format} does not carry the warning"
        );
    }
}

#[test]
fn any_cut_point_ends_quickly_without_a_panic() {
    let whole = xlsx(&employee_rows(12));
    let cfg = PreprocessingConfig::default();
    let started = Instant::now();
    let mut cuts = 0;
    let mut read = 0;
    let step = (whole.len() / 200).max(1);
    for cut in (1..whole.len())
        .step_by(step)
        .chain(whole.len() - 80..whole.len())
    {
        cuts += 1;
        if preprocess_parts_named(&whole[..cut], None, Some("staff.xlsx"), &cfg).is_ok() {
            read += 1;
        }
        let _ = oa_convert::convert(&whole[..cut], Some("xlsx"));
    }
    assert!(cuts >= 64, "{cuts}");
    assert!(read > 0);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{cuts} cuts took {:?}",
        started.elapsed()
    );
}

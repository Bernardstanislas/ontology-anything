//! Single compressed files (`t.csv.gz`, `events.jsonl.gz`, `dump.json.gz`,
//! `sitemap.xml.gz`, `t.csv.zst`, `.bz2`, `.xz`) are decompressed and read as the file
//! inside them: the same entities, properties, line numbers and paths as the plain file,
//! with no model call. Bombs, oversize and corrupt streams fail as `InvalidMedia`
//! without a panic; a stream cut short keeps its complete rows with a note. Fixtures are built here in memory; offline, no API key.
#![cfg(feature = "documents")]

#[path = "../crates/oa-convert/tests/fixtures/mod.rs"]
mod fixtures;

use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

use oa_convert::archive::{Budget, ZipLimits};
use ontology_engine::api::{http, OntologyEngine};
use ontology_engine::cli::{content_type_for, inner_content_type, reads_without_model};
use ontology_engine::config::{EngineConfig, PreprocessingConfig};
use ontology_engine::error::EngineError;
use ontology_engine::preprocess::preprocess_parts;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OutputFormat};

const CSV: &str = "name,team,age\nAlice,Core,30\nBob,Infra,41\n";
const NESTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/nested");

fn gz(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// Gzip with the original file name in the header (FNAME), as `gzip t.csv` writes it.
fn gz_named(data: &[u8], name: &str) -> Vec<u8> {
    let mut e = flate2::GzBuilder::new()
        .filename(name)
        .write(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn zst(data: &[u8]) -> Vec<u8> {
    zstd::encode_all(data, 3).unwrap()
}

fn bz2(data: &[u8]) -> Vec<u8> {
    let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn xz(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    lzma_rs::xz_compress(&mut std::io::Cursor::new(data), &mut out).unwrap();
    out
}

fn engine() -> Arc<OntologyEngine> {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    engine
}

fn options() -> ExtractionOptions {
    ExtractionOptions {
        output_format: OutputFormat::PropertyGraph,
        ..Default::default()
    }
}

async fn extract(data: &[u8], name: &str) -> Value {
    let ct = content_type_for(Path::new(name));
    engine()
        .extract_sync(data, name.to_string(), ct.map(str::to_string), options())
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Entities and relations without the input hash, which names the bytes uploaded.
fn facts(doc: &Value) -> Value {
    fn strip(v: &mut Value) {
        match v {
            Value::Object(m) => {
                m.remove("source_blake3");
                m.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut v = serde_json::json!({
        "entities": doc["entities"],
        "relations": doc["relations"],
    });
    strip(&mut v);
    v
}

fn names(doc: &Value) -> Vec<String> {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["properties"]["name"].as_str().map(str::to_string))
        .collect()
}

fn lines(doc: &Value) -> Vec<u64> {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["provenance"].as_array().unwrap())
        .filter_map(|p| p["line"].as_u64())
        .collect()
}

fn pointers(doc: &Value) -> Vec<String> {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .chain(doc["relations"].as_array().unwrap())
        .flat_map(|f| f["provenance"].as_array().unwrap())
        .filter_map(|p| p["pointer"].as_str().map(str::to_string))
        .collect()
}

fn assert_same(plain: &Value, packed: &Value, packed_bytes: &[u8], what: &str) {
    assert_eq!(packed["meta"]["ai_calls"], 0, "{what}: {}", packed["meta"]);
    assert_eq!(
        facts(plain),
        facts(packed),
        "{what}: facts differ from the plain file"
    );
    assert_eq!(
        packed["meta"]["source_blake3"].as_str(),
        Some(blake3::hash(packed_bytes).to_hex().as_str()),
        "{what}: the input hash names the bytes the user gave"
    );
}

#[tokio::test]
async fn csv_gz_zst_bz2_xz_read_like_the_plain_csv() {
    let plain = extract(CSV.as_bytes(), "t.csv").await;
    assert_eq!(plain["meta"]["ai_calls"], 0);
    assert_eq!(names(&plain), ["Alice", "Bob"]);
    assert_eq!(lines(&plain), [2, 3]);
    for (name, bytes) in [
        ("t.csv.gz", gz(CSV.as_bytes())),
        ("t.csv.zst", zst(CSV.as_bytes())),
        ("t.csv.bz2", bz2(CSV.as_bytes())),
        ("t.csv.xz", xz(CSV.as_bytes())),
        ("T.CSV.GZ", gz(CSV.as_bytes())),
    ] {
        let doc = extract(&bytes, name).await;
        assert_same(&plain, &doc, &bytes, name);
        assert_eq!(names(&doc), ["Alice", "Bob"], "{name}");
        assert_eq!(lines(&doc), [2, 3], "{name}: line provenance");
        let alice = &doc["entities"][0];
        assert_eq!(
            alice["properties"]["age"],
            plain["entities"][0]["properties"]["age"]
        );
        assert_eq!(
            alice["provenance"][0]["char_start"],
            plain["entities"][0]["provenance"][0]["char_start"],
            "{name}: char offsets count in the decompressed text"
        );
    }
}

#[tokio::test]
async fn jsonl_json_and_xml_gz_keep_their_paths() {
    for name in ["orders.jsonl", "company.json", "company.xml"] {
        let text = std::fs::read(format!("{NESTED}/{name}")).unwrap();
        let plain = extract(&text, name).await;
        let packed = gz(&text);
        let doc = extract(&packed, &format!("{name}.gz")).await;
        assert_same(&plain, &doc, &packed, name);
        assert!(!doc["entities"].as_array().unwrap().is_empty(), "{name}");
        if name != "orders.jsonl" {
            assert!(
                pointers(&doc).iter().any(|p| p.starts_with('/')),
                "{name}.gz keeps JSON Pointer / XML paths: {:?}",
                pointers(&doc)
            );
        }
    }
}

#[tokio::test]
async fn extensionless_gz_is_known_by_its_bytes() {
    let plain = extract(CSV.as_bytes(), "data.csv").await;
    // No inner extension and no stored name: the CSV is found by its content.
    let packed = gz(CSV.as_bytes());
    let doc = extract(&packed, "data.gz").await;
    assert_eq!(doc["meta"]["ai_calls"], 0);
    assert_eq!(names(&doc), ["Alice", "Bob"]);
    assert_eq!(lines(&doc), lines(&plain));
    // A stored name in the gzip header names the inner file when the outer name does not.
    let named = gz_named(CSV.as_bytes(), "data.csv");
    let doc = engine()
        .extract_sync(
            &named,
            "upload".to_string(),
            Some("application/gzip".into()),
            options(),
        )
        .await
        .unwrap();
    assert_eq!(names(&doc), ["Alice", "Bob"]);
    assert_eq!(doc["meta"]["ai_calls"], 0);
}

#[test]
fn double_extensions_name_the_inner_type() {
    assert_eq!(inner_content_type(Path::new("t.csv.gz")), Some("text/csv"));
    assert_eq!(
        inner_content_type(Path::new("logs/events.jsonl.zst")),
        Some("application/x-ndjson")
    );
    assert_eq!(
        inner_content_type(Path::new("dump.json.bz2")),
        Some("application/json")
    );
    assert_eq!(
        inner_content_type(Path::new("sitemap.xml.xz")),
        Some("application/xml")
    );
    assert_eq!(inner_content_type(Path::new("data.gz")), None);
    assert_eq!(
        content_type_for(Path::new("t.csv.zst")),
        Some("application/zstd")
    );
    assert_eq!(
        content_type_for(Path::new("t.csv.bz2")),
        Some("application/x-bzip2")
    );
    assert_eq!(
        content_type_for(Path::new("t.csv.xz")),
        Some("application/x-xz")
    );
}

#[test]
fn compressed_tables_read_without_a_model_but_prose_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let table = dir.path().join("t.csv.gz");
    std::fs::write(&table, gz(CSV.as_bytes())).unwrap();
    let prose = dir.path().join("notes.txt.zst");
    std::fs::write(
        &prose,
        zst(b"Alice leads the Core team and ships on Friday."),
    )
    .unwrap();
    assert!(reads_without_model(&table));
    assert!(!reads_without_model(&prose));
    // A folder of compressed files lists them all.
    let files = ontology_engine::cli::walk_inputs(dir.path()).unwrap();
    assert!(files.iter().all(|(_, ct)| ct.is_some()), "{files:?}");
}

#[test]
fn gzip_bomb_is_refused_by_ratio_without_panic() {
    // 32 MiB of zeros packs to ~32 KiB: decompression stops at the ratio limit, long
    // before 32 MiB is held.
    let zeros = vec![0u8; 32 << 20];
    for (codec, bomb) in [("gzip", gz(&zeros)), ("zstd", zst(&zeros))] {
        let err = preprocess_parts(
            &bomb,
            Some("application/gzip"),
            &PreprocessingConfig::default(),
        )
        .expect_err("a bomb is refused");
        match err {
            EngineError::InvalidMedia(m) => {
                assert!(m.contains("ratio"), "{codec}: {m}");
                assert!(m.contains(codec), "{codec}: {m}");
            }
            e => panic!("{codec}: not InvalidMedia: {e}"),
        }
    }
}

#[test]
fn oversize_bomb_stops_at_the_size_limit() {
    // 2 MiB of digits packs ~2:1, under the ratio limit, but over a 1 MiB entry limit.
    let text: Vec<u8> = (0u32..(2 << 20))
        .map(|i| b'0' + (i.wrapping_mul(2_654_435_761) >> 28) as u8 % 10)
        .collect();
    let limits = ZipLimits {
        max_entry_bytes: 1 << 20,
        ..ZipLimits::default()
    };
    for packed in [gz(&text), zst(&text), bz2(&text), xz(&text)] {
        let mut budget = Budget::new(&limits);
        let err = oa_convert::compressed::decompress(&packed, &limits, &mut budget)
            .expect_err("over the size limit");
        assert!(err.to_string().contains("size limit"), "{err}");
        assert_eq!(
            budget.bytes_left, limits.max_total_bytes,
            "nothing is spent on a refusal"
        );
    }
    // The archive-wide budget caps it too.
    let mut budget = Budget {
        bytes_left: 1000,
        entries_left: 10,
    };
    assert!(
        oa_convert::compressed::decompress(&gz(&text), &ZipLimits::default(), &mut budget).is_err()
    );
}

#[test]
fn corrupt_streams_are_invalid_media() {
    let cfg = PreprocessingConfig::default();
    let long = CSV.repeat(200);
    let g = gz(long.as_bytes());
    let mut bad_crc = g.clone();
    let n = bad_crc.len();
    bad_crc[n - 8] ^= 0xFF;
    match preprocess_parts(&bad_crc, None, &cfg) {
        Err(EngineError::InvalidMedia(m)) => assert!(m.contains("cannot read"), "{m}"),
        Err(e) => panic!("gzip crc mismatch: not InvalidMedia: {e}"),
        Ok(_) => panic!("gzip crc mismatch: accepted"),
    }
}

/// A stream cut short keeps the rows that decompressed whole, with a note saying what
/// the cut lost (tests/truncated_inputs.rs checks the rows); `reject_damaged` refuses it.
#[test]
fn truncated_streams_keep_their_complete_rows_or_are_refused() {
    let long = CSV.repeat(4000);
    let g = gz(long.as_bytes());
    let z = zst(long.as_bytes());
    let b = bz2(long.as_bytes());
    let x = xz(long.as_bytes());
    for (what, data) in [
        ("truncated gzip", g[..g.len() / 2].to_vec()),
        ("gzip without trailer", g[..g.len() - 4].to_vec()),
        ("truncated zstd", z[..z.len() / 2].to_vec()),
        ("truncated bzip2", b[..b.len() / 2].to_vec()),
        ("truncated xz", x[..x.len() / 2].to_vec()),
    ] {
        let cfg = PreprocessingConfig::default();
        match preprocess_parts(&data, None, &cfg) {
            Ok(parts) => assert!(
                parts[0].notes.iter().any(|n| n.contains("truncated")),
                "{what}: {:?}",
                parts[0].notes
            ),
            // Nothing complete before the cut: the error says so.
            Err(EngineError::InvalidMedia(m)) => {
                assert!(m.contains("nothing complete to read"), "{what}: {m}")
            }
            Err(e) => panic!("{what}: {e}"),
        }
        let strict = PreprocessingConfig {
            reject_damaged: true,
            ..PreprocessingConfig::default()
        };
        match preprocess_parts(&data, None, &strict) {
            Err(EngineError::InvalidMedia(m)) => assert!(m.contains("truncated"), "{what}: {m}"),
            Err(e) => panic!("{what}: not InvalidMedia: {e}"),
            Ok(_) => panic!("{what}: accepted with reject_damaged"),
        }
    }
}

#[test]
fn tar_gz_is_still_an_archive() {
    let data = fixtures::tar_gz_bytes(&[("notes/atlas.txt", b"Alice Park leads Project Atlas.")]);
    let parts = preprocess_parts(
        &data,
        Some("application/gzip"),
        &PreprocessingConfig::default(),
    )
    .unwrap();
    assert_eq!(parts[0].file.as_deref(), Some("notes/atlas.txt"));
    assert_eq!(parts[0].input.detected_mime, "text/plain");
}

#[test]
fn nested_compression_and_archives_inside_it() {
    let cfg = PreprocessingConfig::default();
    // A gzip of a gzip of a CSV is read; deeper nesting hits the depth limit.
    let twice = gz(&gz(CSV.as_bytes()));
    let parts = preprocess_parts(&twice, None, &cfg).unwrap();
    assert!(!parts.is_empty());
    let deep = gz(&gz(&gz(&gz(CSV.as_bytes()))));
    match preprocess_parts(&deep, None, &cfg) {
        Err(EngineError::InvalidMedia(m)) => assert!(m.contains("nested deeper"), "{m}"),
        other => panic!("too deep: {:?}", other.map(|p| p.len())),
    }
    // A compressed CSV inside a ZIP keeps the entry's name on its facts.
    let zip = fixtures::zip_bytes(&[("exports/t.csv.gz", &gz(CSV.as_bytes()))]);
    let parts = preprocess_parts(&zip, Some("application/zip"), &cfg).unwrap();
    assert_eq!(parts[0].file.as_deref(), Some("exports/t.csv.gz"));
}

#[test]
fn cli_offline_reads_a_folder_of_compressed_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.csv.gz"), gz(CSV.as_bytes())).unwrap();
    std::fs::write(
        dir.path().join("orders.jsonl.zst"),
        zst(&std::fs::read(format!("{NESTED}/orders.jsonl")).unwrap()),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .args(["extract", "--offline"])
        .arg(dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("Alice") && stdout.contains("Bob"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Dana"),
        "the .jsonl.zst is read too: {stdout}"
    );

    // A single compressed CSV.
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .args(["extract", "--offline"])
        .arg(dir.path().join("t.csv.gz"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["meta"]["ai_calls"], 0);
    assert_eq!(names(&doc), ["Alice", "Bob"]);
}

fn multipart(boundary: &str, filename: &str, content_type: &str, file: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\n\
             Content-Type: application/json\r\n\r\n{{\"output_format\":\"property_graph\"}}\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    body
}

async fn upload(filename: &str, content_type: &str, file: &[u8]) -> Value {
    let app = http::router(engine());
    let boundary = "COMPRESSEDBOUNDARY";
    let req = Request::builder()
        .method("POST")
        .uri("/v1/ontology/extract")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart(
            boundary,
            filename,
            content_type,
            file,
        )))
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
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn http_upload_of_gzip_and_zstd_matches_the_plain_csv() {
    let plain = upload("t.csv", "text/csv", CSV.as_bytes()).await;
    assert_eq!(names(&plain), ["Alice", "Bob"]);
    let g = gz(CSV.as_bytes());
    let doc = upload("t.csv.gz", "application/gzip", &g).await;
    assert_same(&plain, &doc, &g, "http gzip");
    let z = zst(CSV.as_bytes());
    let doc = upload("t.csv.zst", "application/zstd", &z).await;
    assert_same(&plain, &doc, &z, "http zstd");
    // Sent as a generic binary with no useful name: magic bytes still find it.
    let doc = upload("upload", "application/octet-stream", &g).await;
    assert_eq!(names(&doc), ["Alice", "Bob"]);
    assert_eq!(doc["meta"]["ai_calls"], 0);
}

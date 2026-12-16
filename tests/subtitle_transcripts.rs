//! Meeting transcripts and subtitles (SRT, WebVTT, SBV) read without a model: speakers,
//! utterances and their cue times in every output format. No network, no API key; every
//! fixture is built here as a string.
#![cfg(feature = "documents")]

use std::io::{Cursor, Write};
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

use ontology_engine::config::PreprocessingConfig;
use ontology_engine::preprocess::preprocess_parts_named;

/// A Teams-style WebVTT: two speakers, three cues, NOTE and STYLE blocks, cue settings.
const MEETING_VTT: &str = "WEBVTT\n\nNOTE exported by Teams\n\nSTYLE\n::cue { color: lime }\n\n\
1\n00:00:05.000 --> 00:00:08.000 align:start position:10%\n<v Alex Chen>We start Project Atlas today.</v>\n\n\
2\n00:00:08.500 --> 00:00:11.000\n<v Dana Kim>I work on Project Atlas with Alex Chen.</v>\n\n\
3\n00:00:11.000 --> 00:00:14.250\n<v Alex Chen>Great, <i>thanks</i> Dana.</v>\n";

/// `(line of the timing line, start_ms, end_ms)` of each cue of [`MEETING_VTT`].
const CUES: [(u64, u64, u64); 3] = [(9, 5_000, 8_000), (13, 8_500, 11_000), (17, 11_000, 14_250)];

const SCHEMA: &str = "entity_types:\n  - name: Person\n    properties:\n      name: { type: string, required: true }\n    keys: [name]\n  - name: Project\n    properties:\n      name: { type: string, required: true }\n    keys: [name]\nrelation_types:\n  - { name: WORKS_ON, source: Person, target: Project }\n";

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(dir)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .arg("extract")
        .args(args)
        .output()
        .expect("binary runs")
}

fn write(dir: &Path, name: &str, data: &[u8]) {
    std::fs::write(dir.join(name), data).unwrap();
}

/// Runs `extract <file> --offline [extra]` on `data` and returns the JSON result.
fn offline_json(name: &str, data: &[u8], extra: &[&str]) -> (Value, Output) {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), name, data);
    write(dir.path(), "s.yaml", SCHEMA.as_bytes());
    let mut args = vec![name, "--offline"];
    args.extend_from_slice(extra);
    let out = run(dir.path(), &args);
    assert_ne!(
        out.status.code(),
        Some(101),
        "panicked: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{name}: {e}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (doc, out)
}

fn of_type<'a>(doc: &'a Value, key: &str, ty: &str) -> Vec<&'a Value> {
    doc[key]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == ty)
        .collect()
}

fn names(doc: &Value, ty: &str) -> Vec<String> {
    let mut v: Vec<String> = of_type(doc, "entities", ty)
        .iter()
        .map(|e| e["properties"]["name"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v
}

fn utterance_texts(doc: &Value) -> Vec<String> {
    let mut u: Vec<(u64, String)> = of_type(doc, "entities", "Utterance")
        .iter()
        .map(|e| {
            (
                e["properties"]["start_ms"].as_u64().unwrap(),
                e["properties"]["text"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    u.sort();
    u.into_iter().map(|(_, t)| t).collect()
}

#[test]
fn teams_vtt_reads_offline_into_speakers_and_utterances() {
    let (doc, out) = offline_json("meeting.vtt", MEETING_VTT.as_bytes(), &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(names(&doc, "Person"), ["Alex Chen", "Dana Kim"]);
    assert_eq!(of_type(&doc, "entities", "Utterance").len(), CUES.len());
    assert_eq!(names(&doc, "Recording"), ["meeting.vtt"]);
    assert_eq!(of_type(&doc, "relations", "SPOKE").len(), CUES.len());
    assert_eq!(of_type(&doc, "relations", "PART_OF").len(), CUES.len());
    assert_eq!(of_type(&doc, "relations", "PARTICIPATED_IN").len(), 2);
    assert_eq!(of_type(&doc, "relations", "NEXT").len(), CUES.len() - 1);
    assert_eq!(
        utterance_texts(&doc),
        [
            "We start Project Atlas today.",
            "I work on Project Atlas with Alex Chen.",
            "Great, thanks Dana."
        ]
    );
    assert_eq!(doc["meta"]["ai_calls"], 0);
    assert!(
        doc["meta"]["warnings"]
            .as_array()
            .is_none_or(|w| w.is_empty()),
        "{}",
        doc["meta"]
    );
}

/// Every provenance of every fact names a cue: its line, start and end match the source.
fn assert_cue_provenance(doc: &Value) {
    let mut n = 0;
    for key in ["entities", "relations"] {
        for f in doc[key].as_array().unwrap() {
            for p in f["provenance"].as_array().unwrap() {
                let got = (
                    p["line"].as_u64().unwrap_or_else(|| panic!("no line: {f}")),
                    p["start_ms"]
                        .as_u64()
                        .unwrap_or_else(|| panic!("no start_ms: {f}")),
                    p["end_ms"]
                        .as_u64()
                        .unwrap_or_else(|| panic!("no end_ms: {f}")),
                );
                assert!(
                    CUES.contains(&got),
                    "{got:?} is not a cue of the source: {f}"
                );
                assert_eq!(p["file"], "meeting.vtt");
                n += 1;
            }
        }
    }
    assert!(n > 10, "only {n} provenances");
}

#[test]
fn every_fact_carries_its_cue_time_and_line() {
    let (doc, _) = offline_json("meeting.vtt", MEETING_VTT.as_bytes(), &[]);
    assert_cue_provenance(&doc);
    let dana = of_type(&doc, "entities", "Utterance")
        .into_iter()
        .find(|u| u["properties"]["speaker"] == "Dana Kim")
        .unwrap();
    assert_eq!(dana["properties"]["start_ms"], 8_500);
    assert_eq!(dana["properties"]["end_ms"], 11_000);
    assert_eq!(dana["properties"]["start"], "00:00:08.500");
    assert_eq!(dana["provenance"][0]["timestamp"], "00:00:08.500");
}

#[test]
fn cue_times_reach_auto_ontology_mcp_turtle_and_property_graph() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "meeting.vtt", MEETING_VTT.as_bytes());
    let text = |fmt: &str| {
        let out = run(dir.path(), &["meeting.vtt", "--offline", "-f", fmt]);
        assert!(
            out.status.success(),
            "{fmt}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let aom: Value = serde_json::from_str(&text("auto_ontology_mcp")).unwrap();
    let mut locators = Vec::new();
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if k == "_locator" {
                        out.push(x.as_str().unwrap_or_default().to_string());
                    }
                    walk(x, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(&aom, &mut locators);
    assert!(!locators.is_empty(), "no _locator in {aom}");
    for l in &locators {
        assert!(
            [
                "00:00:05-00:00:08",
                "00:00:08-00:00:11",
                "00:00:11-00:00:14"
            ]
            .iter()
            .any(|span| l.contains(span)),
            "_locator without a cue span: {l}"
        );
    }
    assert!(
        locators.iter().any(|l| l.ends_with("00:00:05-00:00:08")),
        "{locators:?}"
    );

    let ttl = text("turtle");
    assert!(
        ttl.contains("00:00:08-00:00:11"),
        "turtle lost the cue time"
    );
    assert!(ttl.contains("line 13"), "turtle lost the cue line");

    let pg: Value = serde_json::from_str(&text("property_graph")).unwrap();
    assert_cue_provenance(&pg);
    // JSON-LD keeps the provenance fields themselves.
    let ld: Value = serde_json::from_str(&text("json_ld")).unwrap();
    let ld = ld.to_string();
    assert!(
        ld.contains(r#""end_ms":8000"#)
            && ld.contains(r#""start_ms":5000"#)
            && ld.contains(r#""line":9"#),
        "json_ld lost the cue time"
    );
    for fmt in ["graphml", "neo4j_csv", "mermaid"] {
        let out = text(fmt);
        assert!(out.contains("00:00:05-00:00:08"), "{fmt} lost the cue time");
    }
}

#[test]
fn offline_schema_facts_from_cue_text_keep_the_cue_time() {
    let (doc, out) = offline_json(
        "meeting.vtt",
        MEETING_VTT.as_bytes(),
        &["--schema", "s.yaml"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(names(&doc, "Project"), ["Project Atlas"]);
    let works = of_type(&doc, "relations", "WORKS_ON");
    assert_eq!(works.len(), 1, "{}", doc["relations"]);
    let w = works[0];
    let dana = of_type(&doc, "entities", "Person")
        .into_iter()
        .find(|p| p["properties"]["name"] == "Dana Kim")
        .unwrap();
    assert_eq!(w["source_id"], dana["id"]);
    let p = &w["provenance"][0];
    assert_eq!(
        (p["start_ms"].as_u64(), p["end_ms"].as_u64()),
        (Some(8_500), Some(11_000))
    );
    assert_eq!(p["line"], 13);
    // The project's first mention is in the first cue.
    let project = &of_type(&doc, "entities", "Project")[0];
    let starts: Vec<u64> = project["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["start_ms"].as_u64().unwrap())
        .collect();
    assert_eq!(starts, [5_000, 8_500]);
    assert_cue_provenance(&doc);
}

fn utterances_of(name: &str, data: &[u8]) -> (Value, Vec<String>) {
    let (doc, out) = offline_json(name, data, &[]);
    assert!(
        matches!(out.status.code(), Some(0) | Some(3)),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let t = utterance_texts(&doc);
    (doc, t)
}

const KO_SRT: &str = "1\n00:00:01,000 --> 00:00:03,000\n김민수: 아틀라스 프로젝트를 시작합니다.\n\n2\n00:00:03,500 --> 00:00:05,000\n이지은: 예산은 제가 맡겠습니다.\n";

#[test]
fn damaged_and_encoded_subtitles_read_without_panic() {
    // CP949 (EUC-KR) Korean SRT with Zoom-style speakers.
    let (cp949, _, bad) = encoding_rs::EUC_KR.encode(KO_SRT);
    assert!(!bad);
    let (doc, t) = utterances_of("ko.srt", &cp949);
    assert_eq!(
        t,
        ["아틀라스 프로젝트를 시작합니다.", "예산은 제가 맡겠습니다."]
    );
    assert_eq!(names(&doc, "Person"), ["김민수", "이지은"]);

    // UTF-16 with a BOM.
    let mut utf16 = vec![0xFF, 0xFE];
    for u in KO_SRT.encode_utf16() {
        utf16.extend_from_slice(&u.to_le_bytes());
    }
    let (_, t) = utterances_of("ko16.srt", &utf16);
    assert_eq!(t.len(), 2);

    // CRLF line breaks, a UTF-8 BOM, a missing cue number and extra blank lines.
    let crlf = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,000\r\nAlex: One.\r\n\r\n\r\n\r\n\
                00:00:02,000 --> 00:00:03,000\r\nDana: Two.\r\n\r\n";
    let (doc, t) = utterances_of("crlf.srt", crlf.as_bytes());
    assert_eq!(t, ["One.", "Two."]);
    assert_eq!(names(&doc, "Person"), ["Alex", "Dana"]);

    // A cue that ends before it starts is skipped and counted in meta.warnings.
    let reversed =
        "1\n00:00:01,000 --> 00:00:02,000\nKept.\n\n2\n00:00:09,000 --> 00:00:03,000\nDropped.\n\n\
                    3\n00:00:10,000 --> 00:00:11,000\nAlso kept.\n";
    let (doc, t) = utterances_of("rev.srt", reversed.as_bytes());
    assert_eq!(t, ["Kept.", "Also kept."]);
    let warnings = doc["meta"]["warnings"].to_string();
    assert!(warnings.contains("1 subtitle cues skipped"), "{warnings}");

    // YouTube SBV.
    let sbv = "0:00:01.000,0:00:04.000\nWelcome back.\n\n0:00:04.500,0:00:07.000\nHost: Today we test Atlas.\n";
    let (doc, t) = utterances_of("talk.sbv", sbv.as_bytes());
    assert_eq!(t, ["Welcome back.", "Today we test Atlas."]);
    assert_eq!(names(&doc, "Person"), ["Host"]);

    // A subtitle without an extension is found by its content.
    let (_, t) = utterances_of("transcript", MEETING_VTT.as_bytes());
    assert_eq!(t.len(), 3);
}

#[test]
fn empty_and_cueless_subtitles_fail_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    // An empty file: a clear error, no panic.
    write(dir.path(), "empty.srt", b"");
    let out = run(dir.path(), &["empty.srt", "--offline"]);
    assert!(!out.status.success());
    assert_ne!(out.status.code(), Some(101));
    // A WebVTT with no cue is read as plain text: with a schema it runs and finds nothing.
    write(dir.path(), "none.vtt", b"WEBVTT\n\nNOTE nothing was said\n");
    write(dir.path(), "s.yaml", SCHEMA.as_bytes());
    let parts = preprocess_parts_named(
        b"WEBVTT\n\nNOTE nothing was said\n",
        Some("text/vtt"),
        Some("none.vtt"),
        &PreprocessingConfig::default(),
    )
    .unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].input.detected_mime, "text/plain");
    assert!(parts[0].prebuilt.is_none());
    let out = run(dir.path(), &["none.vtt", "--offline"]);
    assert_ne!(
        out.status.code(),
        Some(101),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in entries {
        w.start_file(*name, SimpleFileOptions::default()).unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap().into_inner()
}

#[test]
fn subtitles_inside_a_zip_take_the_same_path() {
    let srt = "1\n00:00:02,000 --> 00:00:04,000\nSam Ortiz: Hello from the zip.\n";
    let zip = zip_of(&[
        ("calls/meeting.vtt", MEETING_VTT.as_bytes()),
        ("calls/talk.srt", srt.as_bytes()),
    ]);
    let (doc, out) = offline_json("calls.zip", &zip, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        names(&doc, "Person"),
        ["Alex Chen", "Dana Kim", "Sam Ortiz"]
    );
    assert_eq!(names(&doc, "Recording"), ["meeting.vtt", "talk.srt"]);
    let sam = of_type(&doc, "entities", "Utterance")
        .into_iter()
        .find(|u| u["properties"]["speaker"] == "Sam Ortiz")
        .unwrap();
    let p = &sam["provenance"][0];
    assert_eq!(p["file"], "calls/talk.srt");
    assert_eq!(
        (p["start_ms"].as_u64(), p["line"].as_u64()),
        (Some(2_000), Some(2))
    );
}

/// CPU time of the calling thread, where the OS reports it.
fn thread_cpu() -> Option<std::time::Duration> {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid, writable timespec for the duration of the call.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        (rc == 0).then(|| std::time::Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[test]
fn twenty_thousand_cues_read_in_under_two_seconds() {
    let mut srt = String::with_capacity(20_000 * 80);
    for i in 0..20_000u64 {
        let (s, e) = (i * 2_000, i * 2_000 + 1_500);
        let t = |ms: u64| {
            format!(
                "{:02}:{:02}:{:02},{:03}",
                ms / 3_600_000,
                ms / 60_000 % 60,
                ms / 1000 % 60,
                ms % 1000
            )
        };
        let who = if i % 2 == 0 { "Alex Chen" } else { "Dana Kim" };
        srt.push_str(&format!(
            "{}\n{} --> {}\n{who}: Line number {i}.\n\n",
            i + 1,
            t(s),
            t(e)
        ));
    }
    let (wall, cpu) = (std::time::Instant::now(), thread_cpu());
    let parts = preprocess_parts_named(
        srt.as_bytes(),
        Some("application/x-subrip"),
        Some("long.srt"),
        &PreprocessingConfig::default(),
    )
    .unwrap();
    // This thread's CPU time: other tests and builds on a busy machine do not count.
    let elapsed = match (cpu, thread_cpu()) {
        (Some(a), Some(b)) => b - a,
        _ => wall.elapsed(),
    };
    eprintln!("20,000 cues: {elapsed:?} CPU, {:?} wall", wall.elapsed());
    let prebuilt = parts[0].prebuilt.as_ref().unwrap();
    let utterances = prebuilt
        .entities
        .iter()
        .filter(|e| e.entity_type == "Utterance")
        .count();
    assert_eq!(utterances, 20_000);
    let last = prebuilt
        .entities
        .iter()
        .rev()
        .find(|e| e.entity_type == "Utterance")
        .unwrap();
    assert_eq!(last.provenance[0].start_ms, Some(19_999 * 2_000));
    assert_eq!(last.provenance[0].end_ms, Some(19_999 * 2_000 + 1_500));
    assert!(elapsed.as_secs_f64() < 2.0, "20,000 cues took {elapsed:?}");
}

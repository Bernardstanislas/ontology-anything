//! Log files read without a model: Apache/nginx access logs, syslog (RFC 3164, RFC 5424)
//! and logfmt become entities and relations whose every fact cites its file, line and
//! the log's own time, in every output format. Secrets in the lines never reach the
//! output. No network, no API key; every fixture is built here as a string.
#![cfg(feature = "documents")]

use std::io::{Cursor, Write};
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

use ontology_engine::config::PreprocessingConfig;
use ontology_engine::preprocess::preprocess_parts_named;

/// nginx combined (lines 1, 2), Apache common (line 3). Line 1 carries a token in its
/// query, line 2 a bearer credential in its user agent and a URL password in its referrer.
const ACCESS: &str = "203.0.113.7 - alice [10/Oct/2026:13:55:36 -0700] \"GET /api/orders?page=2&access_token=tok_SECRET_1 HTTP/1.1\" 200 2326 \"https://shop.example.com/cart\" \"Mozilla/5.0 (Macintosh)\"\n\
198.51.100.4 - - [10/Oct/2026:13:56:01 +0900] \"POST /api/login HTTP/1.1\" 302 - \"https://bob:hunter2pass@example.com/\" \"curl/8.4.0 Authorization: Bearer sk_live_SECRET_2\"\n\
203.0.113.7 - alice [10/Oct/2026:13:57:00 +0000] \"GET /api/orders?page=3 HTTP/1.1\" 500 0\n";

/// `(line, timestamp)` of each line of [`ACCESS`].
const ACCESS_LINES: [(u64, &str); 3] = [
    (1, "2026-10-10T13:55:36-07:00"),
    (2, "2026-10-10T13:56:01+09:00"),
    (3, "2026-10-10T13:57:00+00:00"),
];

/// RFC 3164 lines (no year) with a Java stack trace under line 2.
const SYSLOG_3164: &str =
    "Oct 10 13:55:36 web01 sshd[4721]: Accepted publickey for deploy from 10.0.0.9\n\
Oct 10 13:55:40 web01 billing[9]: ERROR charge failed\n\
\tat com.shop.Billing.charge(Billing.java:42)\n\
\tat com.shop.Api.run(Api.java:7)\n\
Oct 10 13:56:00 db01 sshd[77]: Accepted password for root\n";

/// RFC 5424 lines: PRI, ISO time, structured data.
const SYSLOG_5424: &str = "<165>1 2026-10-11T22:14:15.003Z mymachine.example.com evntslog - ID47 [exampleSDID@32473 iut=\"3\"] An application event\n\
<34>1 2026-10-11T22:14:16.000+09:00 mymachine.example.com su 812 - - 'su root' failed for lonvick\n";

/// logfmt: quoted values, a secret, repeated short values.
const LOGFMT: &str = "time=2026-01-05T10:00:00Z level=info user=ann path=/api/a status=200 msg=\"order placed\" password=pw_SECRET_3\n\
time=2026-01-05T10:00:05Z level=error user=bob path=/api/b status=500 msg=\"db \\\"orders\\\" timeout\"\n\
time=2026-01-05T10:00:09Z level=info user=ann path=/api/a status=200 msg=\"order shipped\"\n\
time=2026-01-05T10:01:00Z level=info user=bob path=/api/a status=200 msg=\"order viewed\"\n\
time=2026-01-05T10:01:30Z level=warn user=ann path=/api/b status=429 msg=\"rate limited\"\n\
time=2026-01-05T10:02:00Z level=info user=cy path=/api/a status=200 msg=\"order placed again\"\n\
time=2026-01-05T10:02:30Z level=error user=bob path=/api/b status=500 msg=\"db timeout again\"\n\
time=2026-01-05T10:03:00Z level=info user=ann path=/api/a status=200 msg=\"order closed\"\n";

/// `(line, timestamp)` of each line of [`LOGFMT`].
const LOGFMT_LINES: [(u64, &str); 8] = [
    (1, "2026-01-05T10:00:00Z"),
    (2, "2026-01-05T10:00:05Z"),
    (3, "2026-01-05T10:00:09Z"),
    (4, "2026-01-05T10:01:00Z"),
    (5, "2026-01-05T10:01:30Z"),
    (6, "2026-01-05T10:02:00Z"),
    (7, "2026-01-05T10:02:30Z"),
    (8, "2026-01-05T10:03:00Z"),
];

const SECRETS: [&str; 4] = [
    "tok_SECRET_1",
    "sk_live_SECRET_2",
    "hunter2pass",
    "pw_SECRET_3",
];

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

fn no_panic(name: &str, out: &Output) {
    assert_ne!(
        out.status.code(),
        Some(101),
        "{name} panicked: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs `extract <file> --offline [extra]` on `data` and returns the JSON result.
fn offline_json(name: &str, data: &[u8], extra: &[&str]) -> (Value, Output) {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), name, data);
    let mut args = vec![name, "--offline"];
    args.extend_from_slice(extra);
    let out = run(dir.path(), &args);
    no_panic(name, &out);
    let doc = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{name}: {e}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (doc, out)
}

fn ok_json(name: &str, data: &[u8]) -> Value {
    let (doc, out) = offline_json(name, data, &[]);
    assert!(
        out.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(doc["meta"]["ai_calls"], 0);
    doc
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

fn warnings(doc: &Value) -> String {
    doc["meta"]["warnings"].to_string()
}

/// Every provenance of every fact names `file` and one of `lines` (with its time).
fn assert_line_provenance(doc: &Value, file: &str, lines: &[(u64, &str)]) {
    let mut n = 0;
    for key in ["entities", "relations"] {
        for f in doc[key].as_array().unwrap() {
            for p in f["provenance"].as_array().unwrap() {
                let line = p["line"].as_u64().unwrap_or_else(|| panic!("no line: {f}"));
                let (_, ts) = lines
                    .iter()
                    .find(|(l, _)| *l == line)
                    .unwrap_or_else(|| panic!("line {line} is not an entry: {f}"));
                assert_eq!(p["timestamp"], *ts, "{f}");
                assert_eq!(p["file"], file, "{f}");
                n += 1;
            }
        }
    }
    assert!(n >= lines.len() * 2, "only {n} provenances");
}

#[test]
fn nginx_access_log_reads_offline_into_requests() {
    let doc = ok_json("access.log", ACCESS.as_bytes());
    assert_eq!(of_type(&doc, "entities", "Request").len(), 3);
    assert_eq!(names(&doc, "Client"), ["198.51.100.4", "203.0.113.7"]);
    assert_eq!(names(&doc, "User"), ["alice"]);
    assert_eq!(
        names(&doc, "Endpoint"),
        ["GET /api/orders", "POST /api/login"]
    );
    assert_eq!(names(&doc, "UserAgent").len(), 2);
    assert_eq!(of_type(&doc, "relations", "SENT").len(), 3);
    assert_eq!(of_type(&doc, "relations", "REQUESTED").len(), 3);
    assert_eq!(of_type(&doc, "relations", "MADE_BY").len(), 2);
    let first = of_type(&doc, "entities", "Request")
        .into_iter()
        .find(|r| r["properties"]["name"] == "access.log:1")
        .unwrap();
    let p = &first["properties"];
    assert_eq!(p["status"], 200);
    assert_eq!(p["bytes"], 2326);
    assert_eq!(p["method"], "GET");
    assert_eq!(p["protocol"], "HTTP/1.1");
    assert_eq!(p["referrer"], "https://shop.example.com/cart");
    assert_eq!(p["time"], "2026-10-10T13:55:36-07:00");
    // The schema types them: integers and an offset-keeping datetime.
    let request = doc["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Request")
        .unwrap();
    assert_eq!(request["properties"]["status"]["type"], "integer");
    assert_eq!(request["properties"]["bytes"]["type"], "integer");
    assert_eq!(request["properties"]["time"]["type"], "datetime");
    assert_line_provenance(&doc, "access.log", &ACCESS_LINES);
}

#[test]
fn syslog_reads_offline_and_never_invents_a_year() {
    let doc = ok_json("app.log", SYSLOG_3164.as_bytes());
    assert_eq!(of_type(&doc, "entities", "LogEntry").len(), 3);
    assert_eq!(names(&doc, "Host"), ["db01", "web01"]);
    assert_eq!(names(&doc, "Process"), ["billing", "sshd", "sshd"]);
    assert_eq!(of_type(&doc, "relations", "LOGGED_BY").len(), 3);
    assert_eq!(of_type(&doc, "relations", "RUNS_ON").len(), 3);
    let err = of_type(&doc, "entities", "LogEntry")
        .into_iter()
        .find(|e| e["properties"]["name"] == "app.log:2")
        .unwrap();
    let p = &err["properties"];
    assert_eq!(p["severity"], "error");
    assert_eq!(p["pid"], 9);
    assert_eq!(p["time_text"], "Oct 10 13:55:40");
    assert!(p.get("time").is_none(), "no datetime without a year: {p}");
    // The stack trace belongs to the entry above it.
    assert!(
        p["message"]
            .as_str()
            .unwrap()
            .contains("at com.shop.Api.run(Api.java:7)"),
        "{p}"
    );
    let w = warnings(&doc);
    assert!(w.contains("3 syslog lines (RFC 3164) have no year"), "{w}");
    assert!(w.contains("2 continuation lines"), "{w}");
    assert!(!w.contains("did not match"), "{w}");
    assert_ne!(doc["meta"]["partial"], true);
    assert!(
        !doc.to_string().contains("2026-10-10"),
        "a year was invented"
    );
    assert_line_provenance(
        &doc,
        "app.log",
        &[
            (1, "Oct 10 13:55:36"),
            (2, "Oct 10 13:55:40"),
            (5, "Oct 10 13:56:00"),
        ],
    );

    let doc = ok_json("events.log", SYSLOG_5424.as_bytes());
    let entries = of_type(&doc, "entities", "LogEntry");
    assert_eq!(entries.len(), 2);
    let e = &entries[0]["properties"];
    assert_eq!(e["time"], "2026-10-11T22:14:15.003Z");
    assert_eq!(e["severity"], "notice");
    assert_eq!(e["facility"], "local4");
    assert_eq!(e["msgid"], "ID47");
    assert_eq!(e["message"], "An application event");
    assert_eq!(entries[1]["properties"]["pid"], 812);
    assert_eq!(entries[1]["properties"]["severity"], "critical");
    assert_eq!(names(&doc, "Host"), ["mymachine.example.com"]);
    assert_line_provenance(
        &doc,
        "events.log",
        &[
            (1, "2026-10-11T22:14:15.003Z"),
            (2, "2026-10-11T22:14:16.000+09:00"),
        ],
    );
    assert!(!warnings(&doc).contains("no year"));
}

#[test]
fn logfmt_rows_take_the_table_induction_path() {
    let doc = ok_json("svc.log", LOGFMT.as_bytes());
    // Repeated short values are their own entities, as a CSV's are.
    assert_eq!(
        names(&doc, "User"),
        ["ann", "bob", "cy"],
        "{}",
        doc["entities"]
    );
    let rows: Vec<&Value> = doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["properties"]["status"].is_number())
        .collect();
    assert_eq!(rows.len(), 8, "{}", doc["entities"]);
    let quoted = rows
        .iter()
        .find(|r| r["properties"]["status"] == 500)
        .unwrap();
    assert!(
        quoted.to_string().contains(r#"db \"orders\" timeout"#),
        "{quoted}"
    );
    // Types are inferred from the values, as a CSV's are.
    let row_type = doc["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["properties"].get("status").is_some())
        .unwrap();
    assert_eq!(row_type["properties"]["status"]["type"], "integer");
    assert_eq!(row_type["properties"]["time"]["type"], "datetime");
    assert_line_provenance(&doc, "svc.log", &LOGFMT_LINES);
    assert!(
        warnings(&doc).contains("1 secret values"),
        "{}",
        warnings(&doc)
    );
}

/// Every `_locator` string in an auto-ontology-mcp document.
fn locators(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == "_locator" {
                    out.push(x.as_str().unwrap_or_default().to_string());
                }
                locators(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| locators(x, out)),
        _ => {}
    }
}

const FORMATS: [&str; 7] = [
    "property_graph",
    "json_ld",
    "turtle",
    "neo4j_csv",
    "graphml",
    "mermaid",
    "auto_ontology_mcp",
];

#[test]
fn every_format_keeps_line_and_time_and_no_secret() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "access.log", ACCESS.as_bytes());
    write(dir.path(), "svc.log", LOGFMT.as_bytes());
    for (file, line2_time) in [
        ("access.log", "2026-10-10T13:56:01+09:00"),
        ("svc.log", "2026-01-05T10:00:05Z"),
    ] {
        for fmt in FORMATS {
            let out = run(dir.path(), &[file, "--offline", "-f", fmt]);
            no_panic(fmt, &out);
            assert!(
                out.status.success(),
                "{file} {fmt}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let text = String::from_utf8(out.stdout).unwrap();
            for s in SECRETS {
                assert!(!text.contains(s), "{file} {fmt} leaked {s}");
            }
            match fmt {
                "property_graph" => {
                    let doc: Value = serde_json::from_str(&text).unwrap();
                    let lines: Vec<(u64, &str)> = if file == "access.log" {
                        ACCESS_LINES.to_vec()
                    } else {
                        LOGFMT_LINES.to_vec()
                    };
                    assert_line_provenance(&doc, file, &lines);
                }
                "json_ld" => {
                    assert!(
                        text.contains(r#""line":2"#) && text.contains(line2_time),
                        "{file} json_ld lost the line or time"
                    );
                }
                "auto_ontology_mcp" => {
                    let doc: Value = serde_json::from_str(&text).unwrap();
                    let mut l = Vec::new();
                    locators(&doc, &mut l);
                    assert!(!l.is_empty(), "no _locator");
                    for x in &l {
                        assert!(x.starts_with(&format!("{file}, line ")), "{x}");
                    }
                    assert!(
                        l.iter()
                            .any(|x| x == &format!("{file}, line 2, {line2_time}")),
                        "{l:?}"
                    );
                }
                _ => assert!(
                    text.contains("line 2") && text.contains(line2_time),
                    "{file} {fmt} lost the line or time"
                ),
            }
        }
    }
    // Redacted values stay visible as such in the quotes.
    let out = run(dir.path(), &["access.log", "--offline"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("access_token=REDACTED"), "{text}");
    assert!(text.contains("Bearer REDACTED"));
    assert!(text.contains("bob:REDACTED@example.com"));
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert!(
        warnings(&doc).contains("3 secret values"),
        "{}",
        warnings(&doc)
    );
    assert_ne!(doc["meta"]["partial"], true);
}

#[test]
fn unmatched_lines_are_counted_not_dropped_silently() {
    let mut log = ACCESS.repeat(2);
    log.insert_str(
        ACCESS.lines().next().unwrap().len() + 1,
        "### rotated by logrotate ###\n",
    );
    let (doc, out) = offline_json("access.log", log.as_bytes(), &[]);
    assert!(
        matches!(out.status.code(), Some(0) | Some(3)),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(of_type(&doc, "entities", "Request").len(), 6);
    let w = warnings(&doc);
    assert!(
        w.contains(
            "1 log lines did not match the access format and were not read (first at line 2)"
        ),
        "{w}"
    );
    // A later request keeps its own line, one below where it was.
    let last = of_type(&doc, "entities", "Request")
        .into_iter()
        .find(|r| r["properties"]["name"] == "access.log:7")
        .unwrap();
    assert_eq!(last["provenance"][0]["line"], 7);
}

#[test]
fn prose_stays_prose() {
    let dir = tempfile::tempdir().unwrap();
    let prose = "Incident review, Friday.\n\
        The gateway at 10.0.0.1 stopped answering at 13:55.\n\
        One request looked like this: 203.0.113.7 - - [10/Oct/2026:13:55:36 -0700] \"GET / HTTP/1.1\" 500 0\n\
        We restarted it and added a health check.\nlevel=info is what the dashboard showed.\n";
    for name in ["notes.log", "notes.txt", "notes"] {
        write(dir.path(), name, prose.as_bytes());
        let out = run(dir.path(), &[name, "--offline"]);
        no_panic(name, &out);
        assert!(!out.status.success(), "{name} was read as a log");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--offline needs --schema for prose"),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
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
fn rotated_compressed_and_zipped_logs_take_the_same_path() {
    // `access.log.1`: a rotated name with no known extension.
    let doc = ok_json("access.log.1", ACCESS.as_bytes());
    assert_eq!(of_type(&doc, "entities", "Request").len(), 3);
    assert_line_provenance(&doc, "access.log.1", &ACCESS_LINES);

    // `access.log.gz`.
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(ACCESS.as_bytes()).unwrap();
    let gz = e.finish().unwrap();
    let doc = ok_json("access.log.gz", &gz);
    assert_eq!(of_type(&doc, "entities", "Request").len(), 3);
    assert_eq!(doc["entities"][0]["provenance"][0]["line"], 1);
    for s in SECRETS {
        assert!(!doc.to_string().contains(s));
    }

    // Logs inside a ZIP, each fact citing its own entry.
    let zip = zip_of(&[
        ("logs/access.log", ACCESS.as_bytes()),
        ("logs/auth.log", SYSLOG_3164.as_bytes()),
        ("logs/svc.log", LOGFMT.as_bytes()),
    ]);
    let (doc, out) = offline_json("logs.zip", &zip, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(of_type(&doc, "entities", "Request").len(), 3);
    assert_eq!(of_type(&doc, "entities", "LogEntry").len(), 3);
    assert_eq!(names(&doc, "User"), ["alice", "ann", "bob", "cy"]);
    let entry = of_type(&doc, "entities", "LogEntry")[0];
    assert_eq!(entry["provenance"][0]["file"], "logs/auth.log");
    let req = of_type(&doc, "entities", "Request")[0];
    assert_eq!(req["provenance"][0]["file"], "logs/access.log");
    let ann = of_type(&doc, "entities", "User")
        .into_iter()
        .find(|u| u["properties"]["name"] == "ann")
        .unwrap();
    assert_eq!(ann["provenance"][0]["file"], "logs/svc.log");
    assert_eq!(ann["provenance"][0]["line"], 1);
    for s in SECRETS {
        assert!(!doc.to_string().contains(s), "zip leaked {s}");
    }
}

#[test]
fn damaged_encoded_and_empty_logs_never_panic() {
    // CP949 (EUC-KR) syslog with Korean messages.
    let ko = "Oct 10 13:55:36 web01 billing[9]: 결제 실패: 카드 한도 초과\nOct 10 13:55:40 web01 billing[9]: 결제 완료\n";
    let (cp949, _, bad) = encoding_rs::EUC_KR.encode(ko);
    assert!(!bad);
    let doc = ok_json("ko.log", &cp949);
    let msgs: Vec<&str> = of_type(&doc, "entities", "LogEntry")
        .iter()
        .map(|e| e["properties"]["message"].as_str().unwrap())
        .collect();
    assert_eq!(msgs, ["결제 실패: 카드 한도 초과", "결제 완료"]);

    // Broken UTF-8 in a user agent.
    let mut broken = ACCESS.as_bytes().to_vec();
    let at = ACCESS.find("curl").unwrap();
    broken.splice(at..at, [0xff, 0xfe, 0xc3]);
    let (_, out) = offline_json("broken.log", &broken, &[]);
    no_panic("broken.log", &out);

    // One 1 MB line.
    let long = format!(
        "10.0.0.1 - - [10/Oct/2026:13:55:36 -0700] \"GET /{} HTTP/1.1\" 200 1 \"-\" \"{}\"\n",
        "a".repeat(1 << 20),
        "b".repeat(4096)
    );
    let doc = ok_json("long.log", long.as_bytes());
    assert_eq!(of_type(&doc, "entities", "Request").len(), 1);
    assert!(
        doc.to_string().len() < 64 << 10,
        "a 1 MB line is clipped in the output"
    );

    // Empty and blank files: a clear error.
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in [("empty.log", &b""[..]), ("blank.log", &b"\n\n  \n"[..])] {
        write(dir.path(), name, body);
        let out = run(dir.path(), &[name, "--offline"]);
        no_panic(name, &out);
        assert!(!out.status.success(), "{name}");
    }

    // Half lines and junk inside a log: read with a warning.
    let junk = format!(
        "{ACCESS}{ACCESS}{ACCESS}203.0.113.7 - - [10/Oct/2026:13:55:36 -0700] \"GET\n<999>1 x\n"
    );
    let (doc, out) = offline_json("junk.log", junk.as_bytes(), &[]);
    assert!(matches!(out.status.code(), Some(0) | Some(3)));
    assert_eq!(of_type(&doc, "entities", "Request").len(), 9);
    assert!(
        warnings(&doc).contains("2 log lines did not match"),
        "{}",
        warnings(&doc)
    );
    // A NUL byte makes it binary: refused, no panic.
    let nul = format!("{ACCESS}\u{0}\n");
    write(dir.path(), "nul.log", nul.as_bytes());
    let out = run(dir.path(), &["nul.log", "--offline"]);
    no_panic("nul.log", &out);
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
fn fifty_thousand_access_lines_read_in_seconds() {
    const N: usize = 50_000;
    let mut log = String::with_capacity(N * 160);
    for i in 0..N {
        log.push_str(&format!(
            "10.0.{}.{} - user{} [10/Oct/2026:{:02}:{:02}:{:02} +0000] \"GET /api/item/{}?page={} HTTP/1.1\" {} {} \"-\" \"agent/{}\"\n",
            i / 256 % 256,
            i % 256,
            i % 50,
            i / 3600 % 24,
            i / 60 % 60,
            i % 60,
            i % 200,
            i % 7,
            if i % 10 == 0 { 404 } else { 200 },
            i * 3,
            i % 5
        ));
    }
    let (wall, cpu) = (std::time::Instant::now(), thread_cpu());
    let parts = preprocess_parts_named(
        log.as_bytes(),
        Some("text/plain"),
        Some("access.log"),
        &PreprocessingConfig::default(),
    )
    .unwrap();
    // This thread's CPU time: other tests and builds on a busy machine do not count.
    let elapsed = match (cpu, thread_cpu()) {
        (Some(a), Some(b)) => b - a,
        _ => wall.elapsed(),
    };
    eprintln!(
        "50,000 access lines: {elapsed:?} CPU, {:?} wall",
        wall.elapsed()
    );
    let prebuilt = parts[0].prebuilt.as_ref().unwrap();
    let requests = prebuilt
        .entities
        .iter()
        .filter(|e| e.entity_type == "Request")
        .count();
    assert_eq!(requests, N);
    let last = prebuilt
        .entities
        .iter()
        .rev()
        .find(|e| e.entity_type == "Request")
        .unwrap();
    assert_eq!(last.provenance[0].doc.line, Some(N as u32));
    assert!(
        elapsed.as_secs_f64() < LIMIT_SECS,
        "50,000 lines took {elapsed:?}"
    );
}

/// About twice the CPU time measured on a debug build (1.4 s on an Apple M-series
/// laptop, 2026-12-17; see the test's `eprintln!`).
const LIMIT_SECS: f64 = 3.0;

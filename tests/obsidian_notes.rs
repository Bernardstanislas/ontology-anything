//! Obsidian notes read without a model, by auto-ontology-mcp's `index_vault` rules
//! (AOM-239): notes become `Note` entities, `[[Note]]`, `[[Note|alias]]`,
//! `[[Note#Heading]]`, `![[Embed]]` and `[text](Note.md)` become `LINKS_TO` relations
//! citing the line they are on, every heading section is a passage (`line N` or
//! `lines A-B`), and a note inside the vault names its vault path as `source.original`.
//! The fixture vault (`tests/fixtures/obsidian/`) has frontmatter aliases and tags,
//! invalid YAML, every link syntax, a heading and a link inside a code fence, two notes
//! called `Meeting`, a link to a note that does not exist and an `.obsidian/` folder.
//! No network, no API key.
#![cfg(feature = "documents")]

use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use serde_json::Value;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OutputFormat, SchemaMode};

fn vault() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/obsidian")
}

fn run(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ontology-anything"));
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .env_remove("AUTO_ONTOLOGY_VAULT");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.arg("extract").args(args).output().expect("binary runs")
}

fn json(args: &[&str], envs: &[(&str, &str)]) -> Value {
    let out = run(args, envs);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{args:?}: {e}\n{}", String::from_utf8_lossy(&out.stderr)))
}

fn warnings(doc: &Value) -> Vec<String> {
    doc["meta"]["warnings"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|w| w.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The `n`th line (1-based) of a fixture note.
fn line_of(file: &str, n: u64) -> String {
    let text = std::fs::read_to_string(vault().join(file)).unwrap();
    text.split('\n')
        .nth(n as usize - 1)
        .unwrap()
        .trim()
        .to_string()
}

/// `(source path, target path)` of every relation, by the `path` of its ends.
fn links(doc: &Value) -> BTreeSet<(String, String)> {
    let path: HashMap<&str, &str> = doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap(),
                e["properties"]["path"].as_str().unwrap_or(""),
            )
        })
        .collect();
    doc["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r["type"], "LINKS_TO", "{r}");
            (
                path[r["source_id"].as_str().unwrap()].to_string(),
                path[r["target_id"].as_str().unwrap()].to_string(),
            )
        })
        .collect()
}

/// The links of the fixture vault, resolved like Obsidian: `[[Meeting]]` to the root
/// `Meeting.md` (shortest path), Markdown links relative to the note's folder.
fn vault_links() -> BTreeSet<(String, String)> {
    [
        ("Alpha.md", "Beta.md"),
        ("Alpha.md", "Gamma.md"),
        ("Alpha.md", "Projects/Spec.md"),
        ("Beta.md", "Alpha.md"),
        ("Beta.md", "Meeting.md"),
        ("Gamma.md", "Alpha.md"),
        ("Projects/Spec.md", "Alpha.md"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

/// Every relation cites the line its link is on: that line of the file is its evidence.
fn check_line_cites(doc: &Value) {
    for r in doc["relations"].as_array().unwrap() {
        let provs = r["provenance"].as_array().unwrap();
        assert!(!provs.is_empty(), "{r}");
        for p in provs {
            let file = p["file"].as_str().expect("a link cites its file");
            let line = p["line"].as_u64().expect("a link cites its line");
            assert_eq!(p["evidence"].as_str().unwrap(), line_of(file, line), "{p}");
        }
    }
}

/// Names a fenced or inline-code link, the `.obsidian/` folder or a missing note would
/// have made.
const NEVER: [&str; 4] = ["Fenced Link", "Inline Code", "Ghost", "Missing Note"];

fn check_vault(doc: &Value, ctx: &str) {
    assert_eq!(doc["meta"]["ai_calls"], 0, "{ctx}");
    let notes: BTreeSet<&str> = doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            assert_eq!(e["type"], "Note", "{ctx}: {e}");
            e["properties"]["path"].as_str().unwrap()
        })
        .collect();
    assert_eq!(
        notes,
        BTreeSet::from([
            "Alpha.md",
            "Archive/Meeting.md",
            "Beta.md",
            "Gamma.md",
            "Meeting.md",
            "Projects/Spec.md"
        ]),
        "{ctx}"
    );
    assert_eq!(links(doc), vault_links(), "{ctx}");
    check_line_cites(doc);
    let text = doc.to_string();
    for n in NEVER {
        assert!(
            !doc["entities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["properties"]["name"] == n),
            "{ctx}: {n} made an entity"
        );
        if n != "Missing Note" {
            assert!(!text.contains(n), "{ctx}: {n} was read");
        }
    }
    let ws = warnings(doc);
    assert!(
        ws.iter().any(|w| w.starts_with(
            "obsidian: 1 link to notes that are not in the vault left out, no entity made"
        ) && w.contains("Alpha.md line 21 -> Missing Note")),
        "{ctx}: {ws:?}"
    );
    assert!(
        ws.iter()
            .any(|w| w.starts_with("Gamma.md: frontmatter is not valid YAML")),
        "{ctx}: {ws:?}"
    );
    assert_ne!(doc["meta"]["partial"], true, "{ctx}: warnings only");
}

fn entity<'a>(doc: &'a Value, path: &str) -> &'a Value {
    doc["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["properties"]["path"] == path)
        .unwrap_or_else(|| panic!("no note {path}"))
}

#[test]
fn a_folder_of_notes_becomes_notes_and_line_cited_links_without_a_model() {
    let dir = vault();
    let doc = json(&[dir.to_str().unwrap(), "--offline", "--merge"], &[]);
    check_vault(&doc, "folder --merge");
    // Frontmatter aliases are aliases; frontmatter and body tags are one property.
    let alpha = entity(&doc, "Alpha.md");
    assert_eq!(alpha["properties"]["name"], "Alpha");
    assert_eq!(alpha["aliases"], serde_json::json!(["Project Alpha", "PA"]));
    assert_eq!(alpha["properties"]["tags"], "project, rust, active");
    // Invalid YAML is skipped, the body still read: Gamma links to Alpha.
    assert!(entity(&doc, "Gamma.md")["aliases"].is_null());
    // A frontmatter title is kept beside the file name.
    let spec = entity(&doc, "Projects/Spec.md");
    assert_eq!(spec["properties"]["name"], "Spec");
    assert_eq!(spec["properties"]["title"], "Spec Document");
    // `[[Beta#Goals]]` names its heading; the link cites both lines that state it.
    let beta_id = entity(&doc, "Beta.md")["id"].clone();
    let to_beta = doc["relations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["source_id"] == alpha["id"] && r["target_id"] == beta_id)
        .unwrap();
    assert_eq!(to_beta["properties"]["heading"], "Goals");
    let lines: Vec<(u64, &str)> = to_beta["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["line"].as_u64().unwrap(), p["section"].as_str().unwrap()))
        .collect();
    assert_eq!(lines, [(7, "Alpha"), (11, "Plan")]);
}

fn zip_of(dir: &Path) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    fn add(w: &mut zip::ZipWriter<Cursor<Vec<u8>>>, root: &Path, dir: &Path) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                add(w, root, &p);
            } else {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                w.start_file(rel, SimpleFileOptions::default()).unwrap();
                w.write_all(&std::fs::read(&p).unwrap()).unwrap();
            }
        }
    }
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    add(&mut w, dir, dir);
    w.finish().unwrap().into_inner()
}

#[test]
fn a_zip_of_the_vault_reads_the_same_notes_links_and_sections() {
    let tmp = tempfile::tempdir().unwrap();
    let zip = tmp.path().join("vault.zip");
    std::fs::write(&zip, zip_of(&vault())).unwrap();
    let doc = json(&[zip.to_str().unwrap(), "--offline"], &[]);
    check_vault(&doc, "vault.zip");

    // The same vault as auto_ontology_mcp: a section passage per heading, each naming
    // its note, so a store's [[Note#Heading]] link opens the same lines.
    let aom = json(
        &[
            zip.to_str().unwrap(),
            "--offline",
            "-f",
            "auto_ontology_mcp",
        ],
        &[],
    );
    let passages: BTreeSet<(Option<String>, String)> = aom["passages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            assert_eq!(p["kind"], "quote");
            (
                p["heading"].as_str().map(str::to_string),
                p["locator"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let want: BTreeSet<(Option<String>, String)> = [
        (Some("Alpha"), "Alpha.md, line 7"),
        (Some("Plan"), "Alpha.md, lines 11-21"),
        (Some("Beta"), "Beta.md, line 3"),
        (Some("Goals"), "Beta.md, line 7"),
        (None, "Gamma.md, line 5"),
        (Some("Weekly meeting"), "Meeting.md, line 2"),
        (None, "Archive/Meeting.md, line 1"),
        (None, "Projects/Spec.md, line 4"),
    ]
    .iter()
    .map(|(h, l)| (h.map(str::to_string), l.to_string()))
    .collect();
    assert_eq!(passages, want);
    // Several notes are no one original: index_vault indexes each on its own.
    assert!(aom["source"].get("original").is_none(), "{}", aom["source"]);
}

#[test]
fn a_folder_read_file_by_file_still_resolves_links_across_its_notes() {
    let out = run(&[vault().to_str().unwrap(), "--offline"], &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut all: BTreeSet<(String, String)> = BTreeSet::new();
    let mut files = Vec::new();
    for line in String::from_utf8(out.stdout).unwrap().lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let doc = &row["ontology"];
        assert!(row["error"].is_null(), "{row}");
        assert_eq!(doc["meta"]["ai_calls"], 0);
        files.push(row["file"].as_str().unwrap().to_string());
        all.extend(links(doc));
        for n in NEVER {
            assert!(
                !doc["entities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["properties"]["name"] == n),
                "{n} made an entity"
            );
        }
    }
    assert_eq!(
        files,
        [
            "Alpha.md",
            "Archive/Meeting.md",
            "Beta.md",
            "Gamma.md",
            "Meeting.md",
            "Projects/Spec.md"
        ]
    );
    assert_eq!(all, vault_links());
}

/// Passages of the single note `Alpha.md` as `(heading, locator)`.
fn alpha_passages(aom: &Value) -> Vec<(Option<String>, String)> {
    aom["passages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["heading"].as_str().map(str::to_string),
                p["locator"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn one_note_outside_a_vault_links_to_the_notes_it_names_without_an_original() {
    let alpha = vault().join("Alpha.md");
    let aom = json(
        &[
            alpha.to_str().unwrap(),
            "--offline",
            "-f",
            "auto_ontology_mcp",
        ],
        &[],
    );
    assert_eq!(aom["meta"]["ai_calls"], 0);
    assert_eq!(aom["source"]["kind"], "note");
    assert!(aom["source"].get("original").is_none(), "{}", aom["source"]);
    // The heading in the fence is no section; the fenced lines stay in `Plan`.
    assert_eq!(
        alpha_passages(&aom),
        [
            (Some("Alpha".to_string()), "line 7".to_string()),
            (Some("Plan".to_string()), "lines 11-21".to_string())
        ]
    );
    let alpha_concept = aom["concepts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "Alpha")
        .unwrap();
    let targets: BTreeSet<&str> = alpha_concept["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r["relation"], "links_to");
            r["target"].as_str().unwrap()
        })
        .collect();
    // Outside a vault no link can be checked, so each names its note.
    assert_eq!(
        targets,
        BTreeSet::from(["Beta", "Gamma", "Spec", "Missing Note"])
    );
}

#[test]
fn a_note_in_the_vault_names_its_vault_path_as_the_original() {
    let root = vault();
    let spec = root.join("Projects/Spec.md");
    let spec_s = spec.to_str().unwrap();
    let with = json(
        &[
            spec_s,
            "--offline",
            "-f",
            "auto_ontology_mcp",
            "--vault-root",
            root.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(with["source"]["original"], "Projects/Spec.md");
    assert_eq!(with["source"]["kind"], "note");
    assert_eq!(with["source"]["title"], "Spec Document");
    // The Markdown link resolves against the vault: `../Alpha.md` is `Alpha.md`.
    let paths: BTreeSet<&str> = with["records"][0]["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, BTreeSet::from(["Projects/Spec.md", "Alpha.md"]));

    let without = json(&[spec_s, "--offline", "-f", "auto_ontology_mcp"], &[]);
    assert!(
        without["source"].get("original").is_none(),
        "{}",
        without["source"]
    );

    // AUTO_ONTOLOGY_VAULT counts only when it holds the input.
    let env = json(
        &[spec_s, "--offline", "-f", "auto_ontology_mcp"],
        &[("AUTO_ONTOLOGY_VAULT", root.to_str().unwrap())],
    );
    assert_eq!(env["source"]["original"], "Projects/Spec.md");
    let other = tempfile::tempdir().unwrap();
    let elsewhere = json(
        &[spec_s, "--offline", "-f", "auto_ontology_mcp"],
        &[("AUTO_ONTOLOGY_VAULT", other.path().to_str().unwrap())],
    );
    assert!(elsewhere["source"].get("original").is_none());

    // A note outside the given vault gets no original either.
    let outside = other.path().join("Loose.md");
    std::fs::write(&outside, "Loose links to [[Alpha]].\n").unwrap();
    let loose = json(
        &[
            outside.to_str().unwrap(),
            "--offline",
            "-f",
            "auto_ontology_mcp",
            "--vault-root",
            root.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        loose["source"].get("original").is_none(),
        "{}",
        loose["source"]
    );
}

#[test]
fn every_output_format_writes_the_notes_and_their_links_with_lines() {
    let beta = vault().join("Beta.md");
    let beta = beta.to_str().unwrap();
    for format in ["turtle", "json_ld", "graphml", "mermaid"] {
        let out = run(&[beta, "--offline", "-f", format], &[]);
        assert!(
            out.status.success(),
            "{format}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("LINKS_TO") || text.contains("links_to"),
            "{format}: no link"
        );
        assert!(text.contains("Note"), "{format}: no note");
        if format != "mermaid" {
            // A locator (`Beta.md, Beta, line 3`) or JSON-LD's structured `"line": 3`.
            let compact: String = text.split_whitespace().collect();
            assert!(
                text.contains("line 3") || compact.contains("\"line\":3"),
                "{format}: link line lost"
            );
        }
    }
}

#[tokio::test]
async fn a_request_names_the_note_by_its_vault_path() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    let data = std::fs::read(vault().join("Projects/Spec.md")).unwrap();
    let opts = |root: Option<&str>| ExtractionOptions {
        schema_mode: SchemaMode::Auto,
        output_format: OutputFormat::AutoOntologyMcp,
        vault_root: root.map(str::to_string),
        ..ExtractionOptions::for_request()
    };
    let read = |name: &str, root: Option<&str>| {
        let engine = engine.clone();
        let data = data.clone();
        let name = name.to_string();
        let o = opts(root);
        async move {
            engine
                .extract_sync(&data, name, Some("text/markdown".into()), o)
                .await
                .unwrap()
        }
    };
    let rel = read("Projects/Spec.md", Some("/vault")).await;
    assert_eq!(rel["source"]["original"], "Projects/Spec.md");
    let abs = read("/vault/Projects/Spec.md", Some("/vault/")).await;
    assert_eq!(abs["source"]["original"], "Projects/Spec.md");
    let outside = read("/elsewhere/Spec.md", Some("/vault")).await;
    assert!(outside["source"].get("original").is_none());
    let escape = read("../Spec.md", Some("/vault")).await;
    assert!(escape["source"].get("original").is_none());
    let none = read("Projects/Spec.md", None).await;
    assert!(none["source"].get("original").is_none());
    // The option is part of the request contract (HTTP `options.vault_root`).
    let parsed: ExtractionOptions = serde_json::from_str(r#"{"vault_root": "/vault"}"#).unwrap();
    assert_eq!(parsed.vault_root.as_deref(), Some("/vault"));
}

#[test]
fn markdown_without_frontmatter_or_wikilinks_is_still_prose() {
    let tmp = tempfile::tempdir().unwrap();
    let plain = tmp.path().join("plain.md");
    std::fs::write(&plain, "# Notes\n\nAlice met Bob in Paris.\n").unwrap();
    let out = run(&[plain.to_str().unwrap(), "--offline"], &[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--offline needs --schema"));
    let cfg = ontology_engine::config::PreprocessingConfig::default();
    let parts = ontology_engine::preprocess::preprocess_parts_named(
        b"# Notes\n\nAlice met Bob in Paris.\n",
        Some("text/markdown"),
        Some("plain.md"),
        &cfg,
    )
    .unwrap();
    assert!(parts.iter().all(|p| p.prebuilt.is_none()));
}

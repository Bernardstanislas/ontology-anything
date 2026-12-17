//! A folder passed with `--merge` links its tables by foreign key exactly as a ZIP of the
//! same files does: the same entity ids, the same relations, each fact citing its file by
//! its path in the folder. A key value no row matches is counted in `meta.warnings`, and no
//! row is made up for it. Offline: no API key, no network.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const CUSTOMERS: &str = "customer_id,name,city\nC1,Alice,Seoul\nC2,Bob,Busan\n";
const ORDERS: &str =
    "order_id,customer_id,amount,product_id\nO1,C1,10,P1\nO2,C2,20,P2\nO3,C1,30,P1\n";
const PRODUCTS: &str = "product_id,title\nP1,Pen\nP2,Ink\n";

/// Runs the binary in `dir`; a partial result (exit 3) is a run that did not fail.
fn run_in(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(dir)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .args(args)
        .output()
        .expect("binary runs");
    assert!(
        matches!(out.status.code(), Some(0 | 3)),
        "{args:?} failed ({:?}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// Writes `files` (relative path, content) under `root/dir` and into `root/dir.zip`.
fn fixture(root: &Path, files: &[(&str, &str)]) {
    let zip_file = std::fs::File::create(root.join("dir.zip")).unwrap();
    let mut zip = zip::ZipWriter::new(zip_file);
    for (rel, text) in files {
        let path = root.join("dir").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        zip.start_file(*rel, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn folder(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["extract", "dir", "--offline", "--merge"];
    args.extend_from_slice(extra);
    serde_json::from_slice(&run_in(root, &args)).expect("folder result is JSON")
}

fn zip(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["extract", "dir.zip", "--offline"];
    args.extend_from_slice(extra);
    serde_json::from_slice(&run_in(root, &args)).expect("ZIP result is JSON")
}

fn list<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc[key].as_array().map_or(&[], Vec::as_slice)
}

fn entity_ids(doc: &Value) -> BTreeSet<String> {
    list(doc, "entities")
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect()
}

fn links(doc: &Value) -> BTreeSet<(String, String, String)> {
    list(doc, "relations")
        .iter()
        .map(|r| {
            let s = |k: &str| r[k].as_str().unwrap().to_string();
            (s("type"), s("source_id"), s("target_id"))
        })
        .collect()
}

fn of_type(doc: &Value, ty: &str) -> usize {
    list(doc, "relations")
        .iter()
        .filter(|r| r["type"] == ty)
        .count()
}

fn warnings(doc: &Value) -> Vec<String> {
    list(&doc["meta"], "warnings")
        .iter()
        .map(|w| w.as_str().unwrap().to_string())
        .collect()
}

/// Every `file` the facts cite.
fn cited_files(doc: &Value) -> BTreeSet<String> {
    list(doc, "entities")
        .iter()
        .chain(list(doc, "relations"))
        .flat_map(|x| list(x, "provenance"))
        .map(|p| p["file"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn folder_links_tables_like_the_same_files_zipped() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(
        tmp.path(),
        &[
            ("customers.csv", CUSTOMERS),
            ("orders.csv", ORDERS),
            ("products.csv", PRODUCTS),
        ],
    );
    let (dir, zipped) = (folder(tmp.path(), &[]), zip(tmp.path(), &[]));
    assert_eq!(of_type(&zipped, "HAS_CUSTOMER"), 3);
    assert_eq!(of_type(&zipped, "HAS_PRODUCT"), 3);
    assert_eq!(links(&dir).len(), 6, "{:#?}", links(&dir));
    assert_eq!(links(&dir), links(&zipped));
    assert_eq!(entity_ids(&dir), entity_ids(&zipped));
    assert_eq!(entity_ids(&dir).len(), 7);
    assert_eq!(
        cited_files(&dir),
        BTreeSet::from(["customers.csv", "orders.csv", "products.csv"].map(String::from))
    );
}

#[test]
fn subfolders_link_and_cite_relative_paths() {
    let tmp = tempfile::tempdir().unwrap();
    // Two files named `orders.csv` in different folders keep their own paths.
    let older = "order_id,customer_id,amount\nO7,C2,70\n";
    fixture(
        tmp.path(),
        &[
            ("crm/customers.csv", CUSTOMERS),
            ("sales/orders.csv", ORDERS),
            ("sales/2025/orders.csv", older),
            ("products.csv", PRODUCTS),
        ],
    );
    let (dir, zipped) = (folder(tmp.path(), &[]), zip(tmp.path(), &[]));
    assert_eq!(links(&dir), links(&zipped));
    assert_eq!(entity_ids(&dir), entity_ids(&zipped));
    assert_eq!(of_type(&dir, "HAS_CUSTOMER"), 4, "{:#?}", links(&dir));
    assert_eq!(
        cited_files(&dir),
        BTreeSet::from(
            [
                "crm/customers.csv",
                "products.csv",
                "sales/2025/orders.csv",
                "sales/orders.csv"
            ]
            .map(String::from)
        )
    );
    // Each order cites the file it was read from, not the other `orders.csv`.
    for e in list(&dir, "entities")
        .iter()
        .filter(|e| e["type"] == "Order")
    {
        let want = if e["properties"]["order_id"] == "O7" {
            "sales/2025/orders.csv"
        } else {
            "sales/orders.csv"
        };
        for p in list(e, "provenance") {
            assert_eq!(p["file"], want, "{e}");
        }
    }
    for r in list(&dir, "relations")
        .iter()
        .filter(|r| r["type"] == "HAS_CUSTOMER")
    {
        let file = r["provenance"][0]["file"].as_str().unwrap();
        assert!(
            file.ends_with("orders.csv") && file.starts_with("sales/"),
            "{r}"
        );
    }
}

#[test]
fn prose_beside_tables_is_skipped_offline_and_tables_still_link() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(
        tmp.path(),
        &[
            ("customers.csv", CUSTOMERS),
            (
                "notes.txt",
                "Alice met Bob in Seoul to talk about the next order.\n",
            ),
            ("orders.csv", ORDERS),
            ("products.csv", PRODUCTS),
        ],
    );
    let (dir, zipped) = (folder(tmp.path(), &[]), zip(tmp.path(), &[]));
    assert_eq!(links(&dir).len(), 6);
    assert_eq!(links(&dir), links(&zipped));
    assert_eq!(entity_ids(&dir), entity_ids(&zipped));
    let note = "notes.txt: prose not read (offline mode has no model; pass --schema to read it)";
    for doc in [&dir, &zipped] {
        let w = warnings(doc);
        assert!(w.iter().any(|x| x == note), "{w:?}");
        assert!(!w.iter().any(|x| x.contains("not extracted")), "{w:?}");
    }
}

/// Twelve customers; fourteen orders of nine of them, and one of `C99`, who is not there.
fn orphan_fixture(root: &Path) {
    let mut customers = String::from("customer_id,name,city\n");
    for i in 1..=12 {
        customers.push_str(&format!("C{i},Name {i},City {}\n", i % 3));
    }
    let mut orders = String::from("order_id,customer_id,amount,product_id\n");
    for i in 1..=14 {
        orders.push_str(&format!("O{i},C{},{},P{}\n", i % 9 + 1, i * 10, i % 2 + 1));
    }
    orders.push_str("O99,C99,5,P1\n");
    fixture(
        root,
        &[
            ("customers.csv", &customers),
            ("orders.csv", &orders),
            ("products.csv", PRODUCTS),
        ],
    );
}

#[test]
fn unmatched_foreign_key_values_are_counted_not_invented() {
    let tmp = tempfile::tempdir().unwrap();
    orphan_fixture(tmp.path());
    let (dir, zipped) = (folder(tmp.path(), &[]), zip(tmp.path(), &[]));
    let line = "orders.customer_id: 1 value without a matching row in customers (C99)";
    for doc in [&dir, &zipped] {
        let w = warnings(doc);
        assert!(w.iter().any(|x| x == line), "{w:?}");
        assert_eq!(of_type(doc, "HAS_CUSTOMER"), 14);
        assert_eq!(of_type(doc, "HAS_PRODUCT"), 15);
        let customers: Vec<&Value> = list(doc, "entities")
            .iter()
            .filter(|e| e["type"] == "Customer")
            .collect();
        assert_eq!(customers.len(), 12);
        assert!(
            !customers
                .iter()
                .any(|e| e["properties"]["customer_id"] == "C99"),
            "no customer is made up for C99"
        );
    }
    assert_eq!(links(&dir), links(&zipped));
    assert_eq!(entity_ids(&dir), entity_ids(&zipped));
}

#[test]
fn turtle_and_aom_outputs_keep_the_links() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(
        tmp.path(),
        &[
            ("customers.csv", CUSTOMERS),
            ("orders.csv", ORDERS),
            ("products.csv", PRODUCTS),
        ],
    );
    let ttl = String::from_utf8(run_in(
        tmp.path(),
        &["extract", "dir", "--offline", "--merge", "-f", "turtle"],
    ))
    .unwrap();
    let triples = ttl
        .lines()
        .filter(|l| l.trim_start().starts_with("oa:has_customer ent:customer_"))
        .count();
    assert_eq!(triples, 3, "{ttl}");

    let aom: Value = serde_json::from_slice(&run_in(
        tmp.path(),
        &[
            "extract",
            "dir",
            "--offline",
            "--merge",
            "-f",
            "auto_ontology_mcp",
        ],
    ))
    .unwrap();
    let rels: Vec<(String, String)> = list(&aom, "concepts")
        .iter()
        .flat_map(|c| {
            list(c, "relations").iter().map(move |r| {
                (
                    c["name"].as_str().unwrap_or("").to_string(),
                    format!(
                        "{}->{}",
                        r["relation"].as_str().unwrap_or(""),
                        r["target"].as_str().unwrap_or("")
                    ),
                )
            })
        })
        .collect();
    assert!(
        rels.contains(&("Order".into(), "has_customer->Customer".into())),
        "{rels:?}"
    );
    let to_people = rels
        .iter()
        .filter(|(_, r)| r == "has_customer->Alice" || r == "has_customer->Bob")
        .count();
    assert_eq!(to_people, 3, "{rels:?}");
}

#[test]
fn user_schema_strict_folder_matches_zip() {
    let tmp = tempfile::tempdir().unwrap();
    fixture(
        tmp.path(),
        &[
            ("customers.csv", CUSTOMERS),
            ("orders.csv", ORDERS),
            ("products.csv", PRODUCTS),
        ],
    );
    std::fs::write(
        tmp.path().join("schema.yaml"),
        "entity_types:
  - name: Customer
    properties:
      customer_id: { type: string }
      name: { type: string, required: true }
      city: { type: string }
    keys: [customer_id]
  - name: Order
    properties:
      order_id: { type: string }
      amount: { type: number }
    keys: [order_id]
relation_types:
  - { name: PLACED_BY, source: Order, target: Customer }
",
    )
    .unwrap();
    let strict = ["--schema", "schema.yaml", "-m", "strict"];
    let (dir, zipped) = (folder(tmp.path(), &strict), zip(tmp.path(), &strict));
    assert_eq!(of_type(&dir, "PLACED_BY"), 3, "{:#?}", links(&dir));
    assert_eq!(links(&dir), links(&zipped));
    assert_eq!(entity_ids(&dir), entity_ids(&zipped));
}

#[test]
fn too_many_table_files_are_read_one_by_one_with_a_note() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("dir");
    std::fs::create_dir_all(&dir).unwrap();
    // One file over the limit of 256 table files read together.
    for i in 0..257 {
        std::fs::write(
            dir.join(format!("t{i:03}.csv")),
            format!("code_{i},label\nK{i}a,A\nK{i}b,B\n"),
        )
        .unwrap();
    }
    let doc = folder(tmp.path(), &[]);
    let w = warnings(&doc);
    assert!(
        w.iter().any(|x| x.starts_with("257 table files (")
            && x.contains(
                "each was read on its own and foreign keys between files were not linked"
            )),
        "{w:?}"
    );
    assert_eq!(list(&doc, "entities").len(), 257 * 2);
}

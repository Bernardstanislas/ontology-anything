//! A foreign key over several columns is one relation (one join on every pair), from SQL
//! DDL, in the `auto_ontology_mcp` and `property_graph` outputs, and from an
//! auto-ontology-mcp export whose `relationships` name their keys under `constraints`
//! (auto-ontology-mcp 94c55333). Offline, no API key, no network.

use ontology_engine::schema::aom::schema_from_aom_with_warnings;
use ontology_engine::schema::sql::schema_from_sql_with_warnings;
use ontology_engine::schema::{KeyColumn, OntologySchema, RelationTypeDef};
use serde_json::{json, Value};
use std::process::Command;

const LINES: &str = "
CREATE TABLE pairs (x INTEGER, y INTEGER, label TEXT, PRIMARY KEY (x, y));
CREATE TABLE lines (line_id INTEGER PRIMARY KEY, a INTEGER, b INTEGER, note TEXT,
    FOREIGN KEY (a, b) REFERENCES pairs(x, y));
CREATE TABLE parents (id INTEGER PRIMARY KEY);
CREATE TABLE children (id INTEGER PRIMARY KEY, p INTEGER REFERENCES parents(id));
";

fn read(sql: &str) -> (OntologySchema, Vec<String>) {
    schema_from_sql_with_warnings(sql).expect("DDL reads")
}

fn rel<'a>(s: &'a OntologySchema, name: &str) -> &'a RelationTypeDef {
    s.relation_types
        .iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no relation {name}: {:#?}", s.relation_types))
}

fn pairs(r: &RelationTypeDef) -> Vec<(&str, &str)> {
    r.key_columns
        .iter()
        .map(|k| (k.source.as_str(), k.target.as_str()))
        .collect()
}

#[test]
fn a_two_column_key_is_one_relation_with_both_pairs() {
    let (s, w) = read(LINES);
    assert!(!w.iter().any(|w| w.contains("composite")), "{w:#?}");
    let from_lines: Vec<_> = s
        .relation_types
        .iter()
        .filter(|r| r.source == "Lines")
        .collect();
    assert_eq!(from_lines.len(), 1, "{from_lines:#?}");
    let r = from_lines[0];
    assert_eq!(r.name, "PAIRS");
    assert_eq!(r.target, "Pairs");
    assert_eq!(r.cardinality.as_deref(), Some("many_to_one"));
    assert_eq!(pairs(r), [("a", "x"), ("b", "y")]);
    assert_eq!(r.key_name.as_deref(), Some("lines(a, b) → pairs(x, y)"));
    // The key columns are the relation now, as a single-column key's column is.
    let lines = s.entity_types.iter().find(|e| e.name == "Lines").unwrap();
    assert!(!lines.properties.contains_key("a") && !lines.properties.contains_key("b"));
    assert!(lines.properties.contains_key("note"));
    // A single-column key keeps today's shape: no pairs, no key name.
    let p = rel(&s, "P");
    assert!(p.key_columns.is_empty() && p.key_name.is_none(), "{p:#?}");
    let raw = serde_json::to_value(p).unwrap();
    assert!(raw.get("key_columns").is_none() && raw.get("key_name").is_none());
}

#[test]
fn referenced_columns_left_out_follow_the_target_primary_key() {
    // The target comes later in the file and declares its key as (y, x).
    let (s, w) = read(
        "CREATE TABLE lines (id INT PRIMARY KEY, a INT, b INT, FOREIGN KEY (a, b) REFERENCES pairs);
         CREATE TABLE pairs (x INT, y INT, PRIMARY KEY (y, x));",
    );
    assert!(w.is_empty(), "{w:#?}");
    let r = rel(&s, "PAIRS");
    assert_eq!(pairs(r), [("a", "y"), ("b", "x")]);
    assert_eq!(r.key_name.as_deref(), Some("lines(a, b) → pairs(y, x)"));
}

#[test]
fn two_keys_on_the_same_columns_stay_two_relations() {
    let (s, w) = read(
        "CREATE TABLE pairs (x INT, y INT, PRIMARY KEY (x, y));
         CREATE TABLE pairs_archive (x INT, y INT, PRIMARY KEY (x, y));
         CREATE TABLE lines (line_id INT PRIMARY KEY, a INT, b INT,
             FOREIGN KEY (a, b) REFERENCES pairs(x, y),
             FOREIGN KEY (a, b) REFERENCES pairs_archive(x, y));",
    );
    assert!(w.is_empty(), "{w:#?}");
    assert_eq!(rel(&s, "PAIRS").target, "Pairs");
    assert_eq!(rel(&s, "PAIRS_ARCHIVE").target, "PairsArchive");
    assert_eq!(pairs(rel(&s, "PAIRS_ARCHIVE")), [("a", "x"), ("b", "y")]);
    assert_eq!(
        rel(&s, "PAIRS_ARCHIVE").key_name.as_deref(),
        Some("lines(a, b) → pairs_archive(x, y)")
    );
}

#[test]
fn constraint_names_name_the_relation_and_alter_table_reads_the_same() {
    let (s, w) = read(
        "CREATE TABLE users (tenant_id INT, id INT, name TEXT, PRIMARY KEY (tenant_id, id));
         CREATE TABLE orders (order_id INT PRIMARY KEY, tenant_id INT NOT NULL, buyer_id INT NOT NULL, seller_id INT,
             CONSTRAINT fk_buyer FOREIGN KEY (tenant_id, buyer_id) REFERENCES users (tenant_id, id));
         ALTER TABLE orders ADD CONSTRAINT fk_seller FOREIGN KEY (tenant_id, seller_id) REFERENCES users (tenant_id, id);
         CREATE TABLE audits (id INT PRIMARY KEY, tenant_id INT, user_id INT,
             FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id),
             FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id));",
    );
    assert!(w.is_empty(), "{w:#?}");
    assert_eq!(
        pairs(rel(&s, "FK_BUYER")),
        [("tenant_id", "tenant_id"), ("buyer_id", "id")]
    );
    assert_eq!(
        pairs(rel(&s, "FK_SELLER")),
        [("tenant_id", "tenant_id"), ("seller_id", "id")]
    );
    // Unnamed keys to one table: the first takes the table's name, the next the
    // source table's prefix.
    assert_eq!(rel(&s, "USERS").source, "Audits");
    assert_eq!(rel(&s, "AUDITS_USERS").source, "Audits");
    // NOT NULL on two columns of one key is one "at least one link" rule.
    let counts: Vec<_> = s
        .constraints
        .iter()
        .filter(|c| c.kind == "relation_count" && c.params["relation"] == "FK_BUYER")
        .collect();
    assert_eq!(counts.len(), 1, "{:#?}", s.constraints);
    let orders = s.entity_types.iter().find(|e| e.name == "Orders").unwrap();
    for col in ["tenant_id", "buyer_id", "seller_id"] {
        assert!(!orders.properties.contains_key(col), "{col}");
    }
}

#[test]
fn a_composite_unique_is_one_unique_rule() {
    let (s, w) = read(
        "CREATE TABLE seats (id INT PRIMARY KEY, room TEXT, seat_no INT, UNIQUE (room, seat_no));
         CREATE TABLE badges (id INT PRIMARY KEY, site TEXT, code TEXT);
         ALTER TABLE badges ADD CONSTRAINT uq_badge UNIQUE (site, code);",
    );
    assert!(!w.iter().any(|w| w.contains("UNIQUE")), "{w:#?}");
    let unique: Vec<_> = s
        .constraints
        .iter()
        .filter(|c| c.kind == "unique")
        .collect();
    assert_eq!(unique.len(), 2, "{unique:#?}");
    assert_eq!(unique[0].target, "Seats");
    assert_eq!(unique[0].params, json!({"properties": ["room", "seat_no"]}));
    assert_eq!(unique[1].target, "Badges");
    assert_eq!(unique[1].properties(), ["site", "code"]);
    s.validate().expect("the rule is a valid schema constraint");
}

fn extract(sql: &str, format: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("schema.sql");
    std::fs::write(&schema, sql).unwrap();
    let csv = dir.path().join("lines.csv");
    std::fs::write(&csv, "line_id,note\n1,first\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .arg("extract")
        .arg(&csv)
        .args([
            "--schema",
            schema.to_str().unwrap(),
            "--offline",
            "-f",
            format,
        ])
        .output()
        .expect("binary runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

#[test]
fn both_outputs_carry_the_pairs_and_the_key_name() {
    let key = "lines(a, b) → pairs(x, y)";
    let want_cols = json!([{"source": "a", "target": "x"}, {"source": "b", "target": "y"}]);

    let aom = extract(LINES, "auto_ontology_mcp");
    let lines = aom["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "Lines")
        .expect("define_entity Lines");
    let fk: Vec<&Value> = lines["ontology"]["constraints"]
        .as_array()
        .expect("ontology.constraints")
        .iter()
        .filter(|c| c["kind"] == "foreign_key")
        .collect();
    assert_eq!(fk.len(), 1, "{lines:#}");
    assert_eq!(fk[0]["params"]["relation"], "PAIRS");
    assert_eq!(fk[0]["params"]["references"], "Pairs");
    assert_eq!(fk[0]["params"]["constraints"], json!([key]));
    assert_eq!(fk[0]["params"]["key_columns"], want_cols);
    let warnings = aom["meta"]["warnings"].to_string();
    assert!(!warnings.contains("composite"), "{warnings}");

    // Our own output reads back as a schema with the key on its relation.
    let (back, w) = schema_from_aom_with_warnings(&aom).expect("reads back");
    assert!(!w.iter().any(|w| w.contains("foreign_key")), "{w:#?}");
    let r = rel(&back, "PAIRS");
    assert_eq!(pairs(r), [("a", "x"), ("b", "y")]);
    assert_eq!(r.key_name.as_deref(), Some(key));

    let pg = extract(LINES, "property_graph");
    let rels = pg["schema"]["relation_types"].as_array().unwrap();
    let r = rels.iter().find(|r| r["name"] == "PAIRS").expect("PAIRS");
    assert_eq!(r["key_columns"], want_cols);
    assert_eq!(r["key_name"], key);
    let p = rels.iter().find(|r| r["name"] == "P").expect("P");
    assert!(p.get("key_columns").is_none() && p.get("key_name").is_none());
    // The property_graph schema reads back unchanged.
    let schema: OntologySchema = serde_json::from_value(pg["schema"].clone()).expect("schema");
    assert_eq!(pairs(rel(&schema, "PAIRS")), [("a", "x"), ("b", "y")]);
}

#[test]
fn a_schema_with_pairs_and_no_name_gets_the_store_name() {
    let r: RelationTypeDef = serde_json::from_value(json!({
        "name": "SPOT", "source": "Visit", "target": "Spot",
        "key_columns": [{"source": "spot_x", "target": "x"}, {"source": "spot_y", "target": "y"}]
    }))
    .unwrap();
    assert_eq!(
        r.key_columns[1],
        KeyColumn {
            source: "spot_y".into(),
            target: "y".into()
        }
    );
    // With no store names at hand, the store's table names follow the type names.
    let key = ontology_engine::serializer::auto_ontology_mcp::relation_key_name(&r, &[]);
    assert_eq!(key.as_deref(), Some("visits(spot_x, spot_y) → spots(x, y)"));
    // A typo in the new keys is named, as for every other schema key.
    let err = ontology_engine::schema::check_schema_keys(&json!({
        "relation_types": [{"name": "SPOT", "source": "Visit", "target": "Spot", "key_column": []}]
    }))
    .unwrap_err();
    assert!(err.contains("did you mean 'key_columns'"), "{err}");
}

/// A scanned multi-tenant database: `tenant_id` is in both keys of `orders` to `users`.
fn tenant_export() -> Value {
    let key_buyer = "orders(tenant_id, buyer_id) → users(tenant_id, id)";
    let key_seller = "orders(tenant_id, seller_id) → users(tenant_id, id)";
    let key_lines = "lines(a, b) → pairs(x, y)";
    let rel = |s: &str, t: &str, keys: &[&str]| {
        json!({"source": s, "target": t, "status": "accepted", "origin": "declared",
               "confidence": 1.0, "role": null, "is_default": true,
               "cardinality": "many_to_one", "description": null, "constraints": keys})
    };
    let term = |name: &str, table: &str, cols: &[&str]| {
        json!({"name": name, "table": table, "status": "draft", "description": null,
               "synonyms": [], "sql_attributes": [],
               "columns": cols.iter().map(|c| json!({"column": c, "display_name": c})).collect::<Vec<_>>()})
    };
    json!({
        "format": "auto-ontology-mcp/v1",
        "datasource": {"name": "shop", "dialect": "sqlite"},
        "tables": [],
        // The seller key's pairs come first and out of key order; position follows the name.
        "relationships": [
            rel("orders.seller_id", "users.id", &[key_seller]),
            rel("orders.tenant_id", "users.tenant_id", &[key_buyer, key_seller]),
            rel("orders.buyer_id", "users.id", &[key_buyer]),
            rel("lines.b", "pairs.y", &[key_lines]),
            rel("lines.a", "pairs.x", &[key_lines]),
            rel("children.p", "parents.id", &["children(p) → parents(id)"]),
        ],
        "terms": [
            term("User", "users", &["tenant_id", "id", "name"]),
            term("Order", "orders", &["order_id", "tenant_id", "buyer_id", "seller_id"]),
            term("Line", "lines", &["line_id", "a", "b"]),
            term("Pair", "pairs", &["x", "y"]),
            term("Child", "children", &["id", "p"]),
            term("Parent", "parents", &["id"]),
        ],
        "term_relations": []
    })
}

#[test]
fn an_export_with_declared_keys_reads_one_relation_per_key() {
    let (s, w) = schema_from_aom_with_warnings(&tenant_export()).expect("reads");
    assert!(w.is_empty(), "nothing unread: {w:#?}");
    let to_users: Vec<_> = s
        .relation_types
        .iter()
        .filter(|r| r.source == "Order" && r.target == "User")
        .collect();
    assert_eq!(to_users.len(), 2, "{:#?}", s.relation_types);
    let by_key = |k: &str| {
        to_users
            .iter()
            .find(|r| r.key_name.as_deref() == Some(k))
            .unwrap_or_else(|| panic!("{k}: {to_users:#?}"))
    };
    let buyer = by_key("orders(tenant_id, buyer_id) → users(tenant_id, id)");
    assert_eq!(
        pairs(buyer),
        [("tenant_id", "tenant_id"), ("buyer_id", "id")]
    );
    let seller = by_key("orders(tenant_id, seller_id) → users(tenant_id, id)");
    assert_eq!(
        pairs(seller),
        [("tenant_id", "tenant_id"), ("seller_id", "id")]
    );
    assert_ne!(buyer.name, seller.name);
    let lines = s
        .relation_types
        .iter()
        .find(|r| r.source == "Line")
        .expect("Line -> Pair");
    assert_eq!(lines.target, "Pair");
    assert_eq!(pairs(lines), [("a", "x"), ("b", "y")]);
    // A single-column key is a plain relation, named after its column.
    let child = s
        .relation_types
        .iter()
        .find(|r| r.source == "Child")
        .expect("Child -> Parent");
    assert_eq!(
        (child.name.as_str(), child.target.as_str()),
        ("P", "Parent")
    );
    assert!(child.key_columns.is_empty());
    s.validate().expect("valid schema");
}

#[test]
fn a_rejected_pair_or_a_pair_with_no_key_stays_unread() {
    let mut v = tenant_export();
    v["relationships"][0]["status"] = json!("rejected");
    v["relationships"][5]
        .as_object_mut()
        .unwrap()
        .remove("constraints");
    let (s, w) = schema_from_aom_with_warnings(&v).expect("reads");
    let w = w.join("\n");
    assert!(
        w.contains("table relationships not read (2)")
            && w.contains("orders.seller_id = users.id")
            && w.contains("children.p = parents.id"),
        "{w}"
    );
    // A key with a rejected pair is dropped whole; the buyer key sharing tenant_id stays.
    assert!(
        w.contains("keys with a rejected pair not read (1): orders(tenant_id, seller_id)"),
        "{w}"
    );
    let keys: Vec<_> = s
        .relation_types
        .iter()
        .filter_map(|r| r.key_name.as_deref())
        .collect();
    assert_eq!(
        keys,
        [
            "orders(tenant_id, buyer_id) → users(tenant_id, id)",
            "lines(a, b) → pairs(x, y)"
        ]
    );
}

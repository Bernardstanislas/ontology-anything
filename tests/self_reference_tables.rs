//! A column that points at the key of its own table (`categories.parent_id`,
//! `employees.manager_id`, `reports_to`) is a self-referencing foreign key: one relation
//! type from the row type to itself, one relation per row that names a parent, none for a
//! root row, and a warning (not a made-up row) for a value no row holds. A number column
//! that is no key by name (`quantity`) stays a property even when its values fall in the
//! key range. Offline: no API key, no network.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

const CATEGORIES: &str = "category_id,name,parent_id\n1,Electronics,\n2,Phones,1\n3,Laptops,1\n4,Smartphones,2\n5,Books,\n6,Fiction,5\n";
const EMPLOYEES: &str = "employee_id,name,manager_id,hired_on\n1,Ada,,2020-01-06\n2,Grace,1,2021-03-01\n3,Linus,1,2021-07-12\n4,Ken,2,2022-02-14\n5,Barbara,99,2023-05-02\n";
const PRODUCTS: &str =
    "product_id,title,category_id,price\n10,Pixel,4,699\n11,ThinkPad,3,1299\n12,Dune,6,9.99\n";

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

/// Writes one file and reads it offline.
fn extract(file: &str, text: &str, extra: &[&str]) -> Value {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join(file), text).unwrap();
    let mut args = vec!["extract", file, "--offline"];
    args.extend_from_slice(extra);
    serde_json::from_slice(&run_in(tmp.path(), &args)).expect("result is JSON")
}

fn list<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc[key].as_array().map_or(&[], Vec::as_slice)
}

/// Relation types from `ty` to `ty`.
fn self_types(doc: &Value, ty: &str) -> Vec<Value> {
    list(&doc["schema"], "relation_types")
        .iter()
        .filter(|r| r["source"] == ty && r["target"] == ty)
        .cloned()
        .collect()
}

fn of_type<'a>(doc: &'a Value, rel: &str) -> Vec<&'a Value> {
    list(doc, "relations")
        .iter()
        .filter(|r| r["type"] == rel)
        .collect()
}

/// Entity id -> its `name` property.
fn name_of(doc: &Value, id: &str) -> String {
    list(doc, "entities")
        .iter()
        .find(|e| e["id"] == id)
        .and_then(|e| e["properties"]["name"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// `(child name, parent name)` of every relation of type `rel`, sorted.
fn pairs(doc: &Value, rel: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = of_type(doc, rel)
        .iter()
        .map(|r| {
            (
                name_of(doc, r["source_id"].as_str().unwrap()),
                name_of(doc, r["target_id"].as_str().unwrap()),
            )
        })
        .collect();
    out.sort();
    out
}

fn warnings(doc: &Value) -> Vec<String> {
    list(&doc["meta"], "warnings")
        .iter()
        .map(|w| w.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_category_tree_in_one_csv_links_each_child_to_its_parent() {
    let doc = extract("categories.csv", CATEGORIES, &[]);
    let rels = self_types(&doc, "Category");
    assert_eq!(rels.len(), 1, "{:#?}", doc["schema"]["relation_types"]);
    let rel = &rels[0];
    assert_eq!(rel["name"], "HAS_PARENT");
    assert_eq!(rel["cardinality"], "many_to_one");
    assert_eq!(
        rel["description"],
        "Foreign key parent_id of table categories into table categories"
    );
    let own = |s: &str, t: &str| (s.to_string(), t.to_string());
    assert_eq!(
        pairs(&doc, "HAS_PARENT"),
        vec![
            own("Fiction", "Books"),
            own("Laptops", "Electronics"),
            own("Phones", "Electronics"),
            own("Smartphones", "Phones"),
        ],
        "one link per row with a parent; none for the roots"
    );
    assert_eq!(list(&doc, "relations").len(), 4);
    // Each link cites its row, as a link between two tables does: the line and the row's
    // text from its name to its parent.
    for r in of_type(&doc, "HAS_PARENT") {
        let p = &r["provenance"][0];
        assert_eq!(p["verified"], true, "{r:#}");
        assert!(p["line"].as_u64().unwrap() >= 2, "{r:#}");
        let ev = p["evidence"].as_str().unwrap();
        let child = name_of(&doc, r["source_id"].as_str().unwrap());
        assert!(ev.contains(&child), "{ev:?} quotes {child}");
    }
    assert!(warnings(&doc)
        .iter()
        .all(|w| !w.contains("without a matching row")));
}

#[test]
fn a_manager_chain_links_employees_and_counts_an_unknown_manager() {
    let doc = extract("employees.csv", EMPLOYEES, &[]);
    let rels = self_types(&doc, "Employee");
    assert_eq!(rels.len(), 1, "{:#?}", doc["schema"]["relation_types"]);
    assert_eq!(rels[0]["name"], "HAS_MANAGER");
    let own = |s: &str, t: &str| (s.to_string(), t.to_string());
    assert_eq!(
        pairs(&doc, "HAS_MANAGER"),
        vec![
            own("Grace", "Ada"),
            own("Ken", "Grace"),
            own("Linus", "Ada")
        ]
    );
    let line = "employees.manager_id: 1 value without a matching row in employees (99)";
    let w = warnings(&doc);
    assert!(w.iter().any(|x| x == line), "{w:?}");
    let employees = list(&doc, "entities")
        .iter()
        .filter(|e| e["type"] == "Employee")
        .count();
    assert_eq!(employees, 5, "no employee is made up for manager 99");

    // `reports_to` names the same link without a key suffix.
    let reports = EMPLOYEES.replacen("manager_id", "reports_to", 1);
    let doc = extract("staff.csv", &reports, &[]);
    let rels = self_types(&doc, "Staff");
    assert_eq!(rels.len(), 1, "{:#?}", doc["schema"]["relation_types"]);
    assert_eq!(of_type(&doc, rels[0]["name"].as_str().unwrap()).len(), 3);
}

#[test]
fn number_columns_that_are_no_keys_stay_properties() {
    for text in [
        "order_id,name,quantity\n1,A,2\n2,B,1\n3,C,3\n4,D,2\n",
        "task_id,name,rank,level\n1,A,2,1\n2,B,3,2\n3,C,1,3\n4,D,4,2\n",
        // A key of another table that happens to fall in this table's key range.
        "order_id,name,customer_id\n1,A,2\n2,B,1\n3,C,3\n4,D,2\n",
    ] {
        let doc = extract("orders.csv", text, &[]);
        assert!(
            list(&doc["schema"], "relation_types").is_empty(),
            "{text}: {:#?}",
            doc["schema"]["relation_types"]
        );
        assert!(list(&doc, "relations").is_empty(), "{text}");
    }
    // One distinct parent is too little to call it a tree.
    let doc = extract(
        "nodes.csv",
        "node_id,name,parent_id\n1,A,\n2,B,1\n3,C,1\n",
        &[],
    );
    assert!(self_types(&doc, "Node").is_empty());
    // Beside a real parent column, `quantity` still links nothing.
    let doc = extract(
        "orders.csv",
        "order_id,name,quantity,parent_order_id\n1,A,2,\n2,B,1,1\n3,C,3,1\n4,D,2,2\n",
        &[],
    );
    let rels = self_types(&doc, "Order");
    assert_eq!(rels.len(), 1, "{:#?}", doc["schema"]["relation_types"]);
    assert_eq!(rels[0]["name"], "HAS_PARENT_ORDER");
    assert_eq!(list(&doc["schema"], "relation_types").len(), 1);
    assert_eq!(list(&doc, "relations").len(), 3);
}

#[test]
fn a_merged_folder_keeps_links_between_tables_and_within_one() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    std::fs::create_dir(&dir).unwrap();
    for (f, t) in [
        ("categories.csv", CATEGORIES),
        ("employees.csv", EMPLOYEES),
        ("products.csv", PRODUCTS),
    ] {
        std::fs::write(dir.join(f), t).unwrap();
    }
    let doc: Value = serde_json::from_slice(&run_in(
        tmp.path(),
        &["extract", "shop", "--offline", "--merge"],
    ))
    .unwrap();
    let types: Vec<(String, String, String)> = list(&doc["schema"], "relation_types")
        .iter()
        .map(|r| {
            let s = |k: &str| r[k].as_str().unwrap().to_string();
            (s("name"), s("source"), s("target"))
        })
        .collect();
    let has = |n: &str, s: &str, t: &str| types.contains(&(n.into(), s.into(), t.into()));
    assert!(has("HAS_CATEGORY", "Product", "Category"), "{types:?}");
    assert!(has("HAS_PARENT", "Category", "Category"), "{types:?}");
    assert!(has("HAS_MANAGER", "Employee", "Employee"), "{types:?}");
    assert_eq!(of_type(&doc, "HAS_CATEGORY").len(), 3);
    assert_eq!(of_type(&doc, "HAS_PARENT").len(), 4);
    assert_eq!(of_type(&doc, "HAS_MANAGER").len(), 3);
    let w = warnings(&doc);
    assert!(
        w.iter()
            .any(|x| x == "employees.manager_id: 1 value without a matching row in employees (99)"),
        "{w:?}"
    );
    // In a folder each link cites its file, as the links between tables do.
    for r in of_type(&doc, "HAS_PARENT")
        .iter()
        .chain(&of_type(&doc, "HAS_MANAGER"))
    {
        let file = r["provenance"][0]["file"].as_str().unwrap_or_default();
        assert!(
            file.ends_with("categories.csv") || file.ends_with("employees.csv"),
            "{r:#}"
        );
    }
}

#[test]
fn other_formats_carry_the_link_between_two_rows_of_one_type() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("categories.csv"), CATEGORIES).unwrap();
    let out = |f: &str| {
        String::from_utf8(run_in(
            tmp.path(),
            &["extract", "categories.csv", "--offline", "-f", f],
        ))
        .unwrap()
    };

    let aom: Value = serde_json::from_str(&out("auto_ontology_mcp")).unwrap();
    let cat = list(&aom, "concepts")
        .iter()
        .find(|c| c["name"] == "Category")
        .expect("a Category concept");
    assert!(
        list(cat, "relations")
            .iter()
            .any(|r| r["target"] == "Category"),
        "{cat:#}"
    );

    // The property graph names both ends' store columns: the parent column and the key.
    let pg: Value = serde_json::from_str(&out("property_graph")).unwrap();
    assert_eq!(list(&pg, "relations").len(), 4, "{pg:#}");
    let cat = list(&pg["schema"], "entity_types")
        .iter()
        .find(|e| e["name"] == "Category")
        .unwrap();
    let cols = &cat["auto_ontology_mcp"]["columns"];
    assert_eq!(cols["parent_id"], "parent_id", "{cat:#}");
    assert_eq!(cols["category_id"], "category_id", "{cat:#}");
    assert_eq!(cat["keys"][0], "category_id");

    let ttl = out("turtle");
    assert_eq!(
        ttl.matches("oa:has_parent ent:category_").count(),
        4,
        "{ttl}"
    );

    let graphml = out("graphml");
    assert_eq!(graphml.matches("<edge ").count(), 4, "{graphml}");

    let neo: Value = serde_json::from_str(&out("neo4j_csv")).unwrap();
    let rels = neo["files"]["relationships.csv"].as_str().unwrap();
    assert_eq!(rels.matches(",HAS_PARENT,").count(), 4, "{rels}");

    let mermaid = out("mermaid");
    assert!(mermaid.contains("HAS_PARENT"), "{mermaid}");
}

#[test]
fn sql_ddl_reads_a_table_referencing_itself() {
    let sql = "CREATE TABLE categories (\n  id INTEGER PRIMARY KEY,\n  name TEXT NOT NULL,\n  parent_id INTEGER REFERENCES categories(id)\n);\nCREATE TABLE employees (\n  employee_id INTEGER PRIMARY KEY,\n  name TEXT,\n  manager_id INTEGER,\n  FOREIGN KEY (manager_id) REFERENCES employees (employee_id)\n);\n";
    let (schema, _) = ontology_engine::schema::sql::schema_from_sql_with_warnings(sql).unwrap();
    // The DDL reader names types after their tables as written (`Categories`).
    let rel = |name: &str| {
        schema
            .relation_types
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("{name}: {:#?}", schema.relation_types))
    };
    for (name, ty) in [("PARENT", "Categories"), ("MANAGER", "Employees")] {
        let r = rel(name);
        assert_eq!((r.source.as_str(), r.target.as_str()), (ty, ty));
        assert_eq!(r.cardinality.as_deref(), Some("many_to_one"));
    }
}

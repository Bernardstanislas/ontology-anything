//! A schema written as plain English sentences, read with no model: types, typed
//! properties, keys, enums, units, relations with cardinality and subtypes. A sentence
//! that does not read, or declarations that disagree, fail before any extraction with
//! every problem and its line, so no person has to check a preview. `ontology-anything
//! schema` prints what was read, and `extract --offline` runs on it with zero AI calls.
//! Offline: no API key, no network.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

use ontology_engine::schema::load::{schema_from_text, SchemaFormat};
use ontology_engine::schema::{ExtractionOptions, OntologySchema};

const SHOP: &str = "# Shop
A Customer has a name, an email (key) and a tier (one of gold, silver or bronze).
A Customer is a person or company that buys from us.
An Order has an order id (key), a total (number, in USD), a placed date
  and a paid flag (boolean, required).
An Order is placed by one Customer.
An Order contains many Products (many to many).
- A Product has a sku (key, unique), a weight (in kg) and a stock count.
- Products belong to a Category.
A Wholesale Customer is a kind of Customer.
A Product's status is one of in stock, back order or discontinued.
A Shipment is identified by its tracking number.
A Shipment has many Orders.
";

fn read(text: &str) -> OntologySchema {
    let (schema, _, format) = schema_from_text(text, "txt").expect("reads");
    assert_eq!(format, SchemaFormat::Prose);
    schema
}

fn prop<'a>(s: &'a OntologySchema, ty: &str, p: &str) -> &'a ontology_engine::schema::PropertyDef {
    let t = s
        .entity_types
        .iter()
        .find(|t| t.name == ty)
        .unwrap_or_else(|| panic!("type {ty}"));
    t.properties.get(p).unwrap_or_else(|| panic!("{ty}.{p}"))
}

fn rel<'a>(s: &'a OntologySchema, name: &str) -> &'a ontology_engine::schema::RelationTypeDef {
    s.relation_types
        .iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("relation {name}"))
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
}

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("oa-prose-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn reads_types_typed_properties_keys_enums_and_units() {
    let s = read(SHOP);
    let names: Vec<&str> = s.entity_types.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Customer",
            "Order",
            "Product",
            "Category",
            "WholesaleCustomer",
            "Shipment"
        ]
    );
    let customer = &s.entity_types[0];
    assert_eq!(customer.keys, ["email"]);
    assert_eq!(
        customer.description.as_deref(),
        Some("A person or company that buys from us")
    );
    assert_eq!(
        prop(&s, "Customer", "tier").enum_values.as_deref(),
        Some(&["gold".to_string(), "silver".into(), "bronze".into()][..])
    );
    // Types from notes, and from the name when no note gives one.
    assert_eq!(prop(&s, "Order", "total").prop_type, "number");
    assert_eq!(prop(&s, "Order", "total").unit.as_deref(), Some("USD"));
    assert_eq!(prop(&s, "Order", "placed_date").prop_type, "date");
    assert_eq!(prop(&s, "Order", "paid_flag").prop_type, "boolean");
    assert!(
        prop(&s, "Order", "paid_flag").required,
        "a line that wraps keeps its note"
    );
    assert_eq!(prop(&s, "Order", "order_id").prop_type, "string");
    assert_eq!(prop(&s, "Product", "stock_count").prop_type, "integer");
    assert_eq!(prop(&s, "Product", "weight").unit.as_deref(), Some("kg"));
    assert_eq!(
        prop(&s, "Product", "status").enum_values.as_deref(),
        Some(
            &[
                "in stock".to_string(),
                "back order".into(),
                "discontinued".into()
            ][..]
        )
    );
    assert!(
        s.constraints
            .iter()
            .any(|c| c.target == "Product.sku" && c.kind == "unique"),
        "{:?}",
        s.constraints
    );
    let shipment = s
        .entity_types
        .iter()
        .find(|t| t.name == "Shipment")
        .unwrap();
    assert_eq!(shipment.keys, ["tracking_number"]);
}

#[test]
fn reads_relations_with_cardinality_and_subtypes() {
    let s = read(SHOP);
    let placed = rel(&s, "PLACED_BY");
    assert_eq!(
        (placed.source.as_str(), placed.target.as_str()),
        ("Order", "Customer")
    );
    assert_eq!(placed.cardinality.as_deref(), Some("many_to_one"));
    let contains = rel(&s, "CONTAINS");
    assert_eq!(
        (contains.source.as_str(), contains.target.as_str()),
        ("Order", "Product")
    );
    assert_eq!(contains.cardinality.as_deref(), Some("many_to_many"));
    // `Products belong to` names the relation `A Product belongs to` would.
    let belongs = rel(&s, "BELONGS_TO");
    assert_eq!(
        (belongs.source.as_str(), belongs.target.as_str()),
        ("Product", "Category")
    );
    assert_eq!(
        belongs.cardinality, None,
        "`a Category` says nothing of how many"
    );
    // A `has` item naming a declared type is a relation, not a property.
    let has = rel(&s, "HAS_ORDER");
    assert_eq!(
        (has.source.as_str(), has.target.as_str()),
        ("Shipment", "Order")
    );
    assert_eq!(has.cardinality.as_deref(), Some("many_to_many"));
    let wholesale = s
        .entity_types
        .iter()
        .find(|t| t.name == "WholesaleCustomer")
        .unwrap();
    assert_eq!(wholesale.subclass_of.as_deref(), Some("Customer"));
}

#[test]
fn reads_the_same_schema_from_a_request_string() {
    let body = serde_json::json!({"ontology_schema": SHOP, "schema_mode": "strict"}).to_string();
    let options = ExtractionOptions::parse(&body).expect("request options");
    options.validate().expect("valid");
    let s = options.ontology_schema.expect("schema");
    assert_eq!(s.entity_types.len(), 6);
    assert_eq!(rel(&s, "PLACED_BY").target, "Customer");
    // Subtypes inherit what the parent declares.
    let wholesale = s
        .entity_types
        .iter()
        .find(|t| t.name == "WholesaleCustomer")
        .unwrap();
    assert!(wholesale.properties.contains_key("email"));
}

#[test]
fn reads_without_misreading_other_formats() {
    let yaml = "entity_types:\n  - name: Person\n    properties:\n      name: string\n";
    assert_eq!(schema_from_text(yaml, "").unwrap().2, SchemaFormat::Yaml);
    let sql = "CREATE TABLE person (id INT PRIMARY KEY, name TEXT);";
    assert_eq!(schema_from_text(sql, "").unwrap().2, SchemaFormat::SqlDdl);
}

#[test]
fn rejects_every_problem_at_once_with_its_line() {
    let bad = "A Customer has a name and an email (key).
An Order has a total (number) and a note (fancy).
An Order is placed by one Custmer.
the weather is nice today
An Order has a total (date).
A Supplier places many Shipments.
A Customer places many Orders.
";
    let err = schema_from_text(bad, "txt").unwrap_err();
    assert!(
        err.starts_with("plain-English schema: 5 problems:"),
        "{err}"
    );
    for want in [
        "line 2: Order.note: `fancy` is not a type",
        "line 3: Custmer is named only here; did you mean Customer?",
        "line 4: cannot read \"the weather is nice today\"",
        "line 5: Order.total is date here but number on line 2",
        "line 7: PLACES joins Customer to Order here but Supplier to Shipment on line 6",
    ] {
        assert!(err.contains(want), "missing `{want}` in:\n{err}");
    }
}

#[test]
fn rejects_conflicting_parents_enums_and_cardinalities() {
    let bad = "A Manager has a name (key).
A Manager is a kind of Employee.
A Manager is a kind of Person.
A Ticket has a state (one of open or closed).
A Ticket's state is one of new, open or done.
A Ticket is assigned to one Manager.
A Ticket is assigned to many Managers.
A Ticket has a size (huge to tiny).
";
    let err = schema_from_text(bad, "txt").unwrap_err();
    for want in [
        "line 3: Manager is a Person here but a Employee on line 2",
        "line 5: Ticket.state is one of new, open, done here but one of open, closed on line 4",
        "line 7: ASSIGNED_TO is many_to_many here but many_to_one on line 6",
        "line 8: Ticket.size: `huge to tiny` is not a type",
    ] {
        assert!(err.contains(want), "missing `{want}` in:\n{err}");
    }
}

#[test]
fn rejects_a_subtype_cycle_before_extraction() {
    let err =
        schema_from_text("A Cat is a kind of Pet.\nA Pet is a kind of Cat.\n", "txt").unwrap_err();
    assert!(err.contains("its own ancestor"), "{err}");
}

#[test]
fn schema_command_prints_the_schema_and_its_warnings() {
    let d = tmp("cmd-ok");
    let f = d.join("people.txt");
    std::fs::write(
        &f,
        "A Person has a name and a birth date.\nA Person works for an Organization.\n",
    )
    .unwrap();
    let out = bin()
        .args(["schema", f.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).expect("JSON on stdout");
    assert_eq!(v["entity_types"][0]["name"], "Person");
    assert_eq!(
        v["entity_types"][0]["properties"]["birth_date"]["type"],
        "date"
    );
    assert_eq!(v["relation_types"][0]["name"], "WORKS_FOR");
    assert_eq!(v["relation_types"][0]["target"], "Organization");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("warning: plain-English schema: Person (line 1) has no key"),
        "{err}"
    );

    let yaml = bin()
        .args(["schema", f.to_str().unwrap(), "--yaml"])
        .output()
        .unwrap();
    assert!(yaml.status.success());
    assert!(String::from_utf8_lossy(&yaml.stdout).contains("name: WORKS_FOR"));
}

#[test]
fn schema_command_fails_with_status_1_and_lists_problems() {
    let d = tmp("cmd-bad");
    let f = d.join("bad.txt");
    std::fs::write(&f, "A Person has a name.\nA Person works for one Organisaton.\nA Company has a name.\nA Person is employed by an Organization (sometimes).\nAn Organization has a name.\n").unwrap();
    let out = bin()
        .args(["schema", f.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "nothing printed on failure");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("line 2: Organisaton is named only here; did you mean Organization?"),
        "{err}"
    );
    assert!(
        err.contains("line 4: `(sometimes)` is not a cardinality"),
        "{err}"
    );
}

fn run_offline(dir: &Path, args: &[&str]) -> Value {
    let out = bin()
        .current_dir(dir)
        .args(args)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("JSON")
}

#[test]
fn offline_extract_reads_a_table_with_a_sentence_schema() {
    let d = tmp("extract");
    std::fs::write(
        d.join("orders.csv"),
        "order id,customer,total,placed date\nO-1,Alice Kim,12.50,2026-03-01\nO-2,Bob Lee,8,2026-03-02\nO-3,Alice Kim,20,2026-03-04\n",
    )
    .unwrap();
    std::fs::write(
        d.join("shop.txt"),
        "An Order has an order id (key), a total (number) and a placed date.\nA Customer has a name (key).\nAn Order is placed by one Customer.\n",
    )
    .unwrap();
    let v = run_offline(
        &d,
        &["extract", "orders.csv", "--schema", "shop.txt", "--offline"],
    );
    assert_eq!(v["meta"]["ai_calls"], 0);
    let ents = v["entities"].as_array().unwrap();
    let count = |t: &str| ents.iter().filter(|e| e["type"] == t).count();
    assert_eq!((count("Order"), count("Customer")), (3, 2));
    let o1 = ents
        .iter()
        .find(|e| e["properties"]["order_id"] == "O-1")
        .unwrap();
    assert_eq!(o1["properties"]["total"], 12.5);
    assert_eq!(o1["properties"]["placed_date"], "2026-03-01");
    let rels = v["relations"].as_array().unwrap();
    assert_eq!(rels.len(), 3);
    assert!(rels.iter().all(|r| r["type"] == "PLACED_BY"));
}

#[test]
fn offline_extract_stops_on_a_bad_sentence_schema() {
    let d = tmp("extract-bad");
    std::fs::write(d.join("orders.csv"), "order id,total\nO-1,3\n").unwrap();
    std::fs::write(
        d.join("shop.txt"),
        "An Order has an order id (key).\nAn Order has a total (maybe).\n",
    )
    .unwrap();
    let out = bin()
        .current_dir(&d)
        .args(["extract", "orders.csv", "--schema", "shop.txt", "--offline"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "no partial output");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("line 2: Order.total: `maybe` is not a type"),
        "{err}"
    );
}

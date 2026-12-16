//! Rules written next to properties (`minimum`, `pattern`, `enum`, `unique`, `key`) read
//! the same as the `constraints` they stand for: same output, same cache key, on the CLI,
//! over HTTP and in a schema a model wrote. Offline: no API key, no network.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use tower::ServiceExt;

use ontology_engine::api::{http, OntologyEngine};
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::load::schema_from_text;
use ontology_engine::schema::OntologySchema;

const DIR: &str = "tests/fixtures/inline_rules";

fn fixture(name: &str) -> String {
    format!("{DIR}/{name}")
}

fn extract(args: &[&str]) -> (bool, Vec<u8>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .arg("extract")
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn offline(schema: &str, format: &str) -> Vec<u8> {
    let (ok, out, err) = extract(&[
        &fixture("inv.csv"),
        "--schema",
        &fixture(schema),
        "-m",
        "strict",
        "--offline",
        "-f",
        format,
    ]);
    assert!(ok, "{schema} -f {format}: {err}");
    out
}

fn offline_json(schema: &str) -> Value {
    serde_json::from_slice(&offline(schema, "property_graph")).expect("stdout is JSON")
}

fn load(path: &str) -> OntologySchema {
    ontology_engine::cli::load_schema(Path::new(env!("CARGO_MANIFEST_DIR")).join(path).as_path())
        .unwrap()
}

fn load_yaml(raw: &str) -> Result<OntologySchema, String> {
    schema_from_text(raw, "yaml").map(|(s, _, _)| s)
}

#[test]
fn inline_rules_and_explicit_constraints_give_the_same_output_and_cache_key() {
    let inline = offline_json("inline.schema.yaml");
    let explicit = offline_json("explicit.schema.yaml");
    for k in ["entities", "relations", "held"] {
        assert_eq!(inline.get(k), explicit.get(k), "{k}");
    }
    assert_eq!(inline["schema"], explicit["schema"]);
    let constraints = inline["schema"]["constraints"].as_array().unwrap();
    let kinds: Vec<&str> = constraints
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    for kind in ["pattern", "range", "unique"] {
        assert!(kinds.contains(&kind), "{kinds:?}");
    }
    assert_eq!(inline["entities"].as_array().unwrap().len(), 3);
    assert_eq!(inline["relations"].as_array().unwrap().len(), 2);

    let a = load(&fixture("inline.schema.yaml"));
    let b = load(&fixture("explicit.schema.yaml"));
    assert_eq!(a, b);
    assert_eq!(a.canonical_hash(), b.canonical_hash());
    assert_eq!(a.entity_types[0].keys, ["sku"]);
    assert_eq!(a.entity_types[0].properties["released"].prop_type, "date");
    assert_eq!(
        a.entity_types[0].properties["category"].enum_values,
        Some(vec!["tools".to_string(), "toys".to_string()])
    );

    // The same constraints in another order are the same cache key.
    let mut c = b.clone();
    c.constraints.reverse();
    assert_ne!(c, b);
    assert_eq!(c.canonical_hash(), b.canonical_hash());

    // A rule written both ways is kept once.
    let both = load_yaml(
        r#"
entity_types:
  - name: Product
    properties:
      sku: {type: string, pattern: "^[A-Z]-\\d+$", unique: true}
constraints:
  - {kind: pattern, target: Product.sku, params: {pattern: "^[A-Z]-\\d+$"}}
  - {kind: unique, target: Product.sku, params: {}}
"#,
    )
    .unwrap();
    assert_eq!(both.constraints.len(), 2, "{:?}", both.constraints);
}

#[test]
fn turtle_and_auto_ontology_mcp_carry_the_inline_rules() {
    let ttl = String::from_utf8(offline("inline.schema.yaml", "turtle")).unwrap();
    for facet in [
        "sh:pattern",
        "sh:minInclusive",
        "sh:maxInclusive",
        "sh:in (",
    ] {
        assert!(ttl.contains(facet), "{facet} missing:\n{ttl}");
    }
    // Everything but the run's timing is the same.
    let timeless = |t: &str| -> String {
        t.lines()
            .filter(|l| !l.contains("oa:elapsed_ms"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(
        timeless(&ttl),
        timeless(&String::from_utf8(offline("explicit.schema.yaml", "turtle")).unwrap())
    );

    let aom: Value =
        serde_json::from_slice(&offline("inline.schema.yaml", "auto_ontology_mcp")).unwrap();
    let product = aom["entities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| {
            e["columns"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["name"] == "sku"))
        })
        .expect("a Product table");
    let col = |n: &str| {
        product["columns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == n)
            .unwrap()
            .clone()
    };
    let sku = col("sku");
    assert_eq!(sku["key"], true);
    let kinds: Vec<&str> = sku["constraints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["pattern", "unique"]);
    assert_eq!(sku["constraints"][0]["pattern"], r"^[A-Z]-\d+$");
    assert_eq!(
        col("price")["constraints"][0]["params"],
        json!({"min": 0, "max": 10000})
    );
    assert_eq!(col("category")["enum_values"], json!(["tools", "toys"]));
}

#[test]
fn misspelled_rule_keys_name_the_rule_never_unit() {
    let err = load_yaml(
        r#"
entity_types:
  - name: Product
    properties:
      category: {type: string, enm: [tools, toys]}
      price: {type: number, minimun: 0}
"#,
    )
    .unwrap_err();
    assert!(
        err.contains("category: unknown key 'enm' (did you mean 'enum'?)"),
        "{err}"
    );
    assert!(
        err.contains("price: unknown key 'minimun' (did you mean 'minimum'?)"),
        "{err}"
    );

    // Each of these loaded with an error before; none may point at `unit`.
    for (rule, hint) in [
        ("enum: [a, b]", None),
        ("min: 0", None),
        ("max: 10", None),
        ("minimum: 0", None),
        ("unique: true", None),
        ("pattern: \"^a\"", None),
        ("uniq: true", Some("did you mean 'unique'")),
        ("mn: 0", Some("did you mean 'min'")),
        ("enmu: [a]", Some("did you mean 'enum'")),
        (
            "exclusiveMinimun: 0",
            Some("did you mean 'exclusiveMinimum'"),
        ),
    ] {
        let expect_ok = hint.is_none();
        let raw = format!(
            "entity_types:\n  - name: T\n    properties:\n      p: {{type: string, {rule}}}\n"
        );
        let got = load_yaml(&raw);
        assert_eq!(got.is_ok(), expect_ok, "{rule}: {got:?}");
        if let Err(e) = got {
            assert!(!e.contains("'unit'"), "{rule}: {e}");
            assert!(e.contains(hint.unwrap()), "{rule}: {e}");
        }
    }
    // A typo of a real key is still named.
    let err = load_yaml(
        "entity_types:\n  - name: T\n    properties:\n      p: {type: number, unti: kg}\n",
    )
    .unwrap_err();
    assert!(err.contains("did you mean 'unit'"), "{err}");
}

#[test]
fn one_line_properties_entity_key_and_required_list_load() {
    let s = load_yaml(
        r#"
entity_types:
  - name: Product
    key: sku
    required: [sku, name]
    unique: [[sku, supplier]]
    properties:
      sku: string
      name: string
      price: number
      supplier: string
  - name: Order
    properties:
      - {name: id, type: string, unique: true}
      - {name: placed, type: string, format: date-time}
      - {name: shipped, type: datetime, less_than_or_equals: placed}
      - {name: email, format: email}
"#,
    )
    .unwrap();
    s.validate().unwrap();
    let p = &s.entity_types[0];
    assert_eq!(p.keys, ["sku"]);
    assert_eq!(p.properties["price"].prop_type, "number");
    assert!(p.properties["sku"].required && p.properties["name"].required);
    assert!(!p.properties["price"].required);
    let o = &s.entity_types[1];
    assert_eq!(o.properties["placed"].prop_type, "datetime");
    assert_eq!(o.properties["email"].prop_type, "string");
    let rule = |kind: &str, target: &str| {
        s.constraints
            .iter()
            .find(|c| c.kind == kind && c.target == target)
            .unwrap_or_else(|| panic!("{kind} on {target}: {:?}", s.constraints))
    };
    assert_eq!(
        rule("unique", "Product").params,
        json!({"properties": ["sku", "supplier"]})
    );
    rule("unique", "Order.id");
    assert_eq!(
        rule("less_than", "Order.shipped").params,
        json!({"other": "placed", "or_equals": true})
    );
    assert!(rule("pattern", "Order.email").params["pattern"].is_string());
}

#[test]
fn contradicting_rules_fail_with_the_property_path() {
    let err = load_yaml(
        r#"
entity_types:
  - name: Product
    properties:
      category: {type: string, enum: [tools, toys], enum_values: [tools]}
"#,
    )
    .unwrap_err();
    assert!(
        err.contains("entity_types[0] (Product).properties.category")
            && err.contains("'enum'")
            && err.contains("'enum_values'"),
        "{err}"
    );

    let err = load_yaml(
        r#"
entity_types:
  - name: Product
    properties:
      price: {type: number, min: 100, max: 10}
"#,
    )
    .unwrap_err();
    assert!(
        err.contains("entity_types[0] (Product).properties.price")
            && err.contains("minimum (100) is above the maximum (10)"),
        "{err}"
    );

    // The CLI says the same.
    let dir = std::env::temp_dir().join(format!("oa-inline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("bad.schema.yaml");
    std::fs::write(
        &bad,
        "entity_types:\n  - name: Product\n    properties:\n      price: {type: number, minimum: 5, exclusiveMaximum: 5}\n",
    )
    .unwrap();
    let (ok, _, err) = extract(&[
        &fixture("inv.csv"),
        "--schema",
        bad.to_str().unwrap(),
        "-m",
        "strict",
        "--offline",
    ]);
    std::fs::remove_dir_all(&dir).ok();
    assert!(!ok);
    assert!(
        err.contains("entity_types[0] (Product).properties.price"),
        "{err}"
    );
}

#[test]
fn rules_a_model_writes_next_to_properties_stay_as_constraints() {
    let raw = r#"Here is the schema:
```json
{"entity_types": [{"name": "Product", "notes": "dropped",
  "properties": [
    {"name": "sku", "type": "string", "pattern": "^[A-Z]-\\d+$", "examples": ["A-1"]},
    {"name": "price", "type": "number", "minimum": 0},
    {"name": "category", "enum": ["tools", "toys"]},
    {"name": "bad", "type": "number", "min": 9, "max": 1}
  ]}], "relation_types": []}
```"#;
    let s = OntologySchema::from_model_text(raw).unwrap();
    s.validate().unwrap();
    let pattern = s
        .constraints
        .iter()
        .find(|c| c.kind == "pattern" && c.target == "Product.sku")
        .expect("the model's pattern is a constraint");
    assert_eq!(pattern.params["pattern"], r"^[A-Z]-\d+$");
    assert!(s
        .constraints
        .iter()
        .any(|c| c.kind == "range" && c.target == "Product.price" && c.params["min"] == 0));
    assert_eq!(
        s.entity_types[0].properties["category"].enum_values,
        Some(vec!["tools".to_string(), "toys".to_string()])
    );
    // Contradicting rules on one property are dropped, the rest kept.
    assert!(!s.constraints.iter().any(|c| c.target == "Product.bad"));
    assert_eq!(s.entity_types[0].properties["bad"].prop_type, "number");
}

#[tokio::test]
async fn http_request_schema_with_inline_rules_matches_the_cli() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    let app = http::router(engine);
    let schema = json!({
        "entity_types": [
            {"name": "Product", "key": ["sku"], "required": ["name"], "properties": {
                "sku": {"type": "string", "required": true, "pattern": "^[A-Z]-\\d+$", "unique": true},
                "name": "string",
                "price": {"type": "number", "minimum": 0, "maximum": 10000},
                "stock": {"type": "integer", "min": 0},
                "released": {"type": "string", "format": "date"},
                "category": {"type": "string", "enum": ["tools", "toys"]}
            }},
            {"name": "Supplier", "key": "name", "properties": {
                "name": {"type": "string", "required": true, "minLength": 2}
            }}
        ],
        "relation_types": [
            {"name": "SUPPLIED_BY", "source": "Product", "target": "Supplier", "cardinality": "many_to_one"}
        ]
    });
    let opts = json!({"schema_mode": "strict", "ontology_schema": schema}).to_string();
    let csv =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture("inv.csv"))).unwrap();
    let boundary = "INLINERULES";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"inv.csv\"\r\nContent-Type: text/csv\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&csv);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\nContent-Type: application/json\r\n\r\n{opts}\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let req = Request::builder()
        .method("POST")
        .uri("/v1/ontology/extract")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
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
    let got: Value = serde_json::from_slice(&bytes).unwrap();
    let cli = offline_json("inline.schema.yaml");
    let strip = |v: &Value| {
        let mut ents: Vec<Value> = v["entities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| json!({"id": e["id"], "type": e["type"], "properties": e["properties"]}))
            .collect();
        ents.sort_by_key(|e| e["id"].to_string());
        ents
    };
    assert_eq!(strip(&got), strip(&cli));
    assert_eq!(got["schema"]["constraints"], cli["schema"]["constraints"]);
}

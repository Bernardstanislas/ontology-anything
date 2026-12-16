//! SHACL shapes as a schema, with zero model calls: `tests/fixtures/schema/shapes.ttl`
//! (Person, Company, worksFor, a required name, an email pattern, an age from 0 to 150, a
//! status from a list, at least one employee, plus an `sh:or` and an `sh:sparql` the schema
//! cannot hold) reads into types, properties and constraints; facts that break them are
//! caught by the validator; the Turtle output carries the same shapes and reads back to the
//! same rules; and the same shapes written in JSON-LD give the same schema.

use serde_json::{json, Value};

use ontology_engine::ir::{Entity, OntologyIR, Relation};
use ontology_engine::pipeline::validator::validate_graph;
use ontology_engine::schema::load::schema_from_text;
use ontology_engine::schema::shacl::property_shapes;
use ontology_engine::schema::{OntologySchema, SchemaMode};

const SHAPES: &str = "tests/fixtures/schema/shapes.ttl";
const SHAPES_JSONLD: &str = "tests/fixtures/schema/shapes.jsonld";

fn read(path: &str) -> (OntologySchema, Vec<String>) {
    let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/").to_owned() + path)
        .unwrap_or_else(|e| panic!("read {path}: {e}"));
    let ext = path.rsplit('.').next().unwrap();
    let (schema, warnings, _) = schema_from_text(&raw, ext).unwrap_or_else(|e| panic!("{e}"));
    schema.validate().unwrap_or_else(|e| panic!("{e}"));
    (schema, warnings)
}

/// `(kind, target, params)` of every constraint, sorted.
fn constraints(s: &OntologySchema) -> Vec<Value> {
    let mut cs: Vec<Value> = s
        .constraints
        .iter()
        .map(|c| json!([c.kind, c.target, c.params]))
        .collect();
    cs.sort_by_key(|v| v.to_string());
    cs
}

fn entity(id: &str, ty: &str, props: Value) -> Entity {
    serde_json::from_value(json!({"id": id, "type": ty, "properties": props})).unwrap()
}

fn relation(id: &str, ty: &str, s: &str, t: &str) -> Relation {
    serde_json::from_value(json!({"id": id, "type": ty, "source_id": s, "target_id": t})).unwrap()
}

/// A graph that keeps every rule: Ada works for Acme.
fn valid_people() -> (Vec<Entity>, Vec<Relation>) {
    (
        vec![
            entity(
                "p1",
                "Person",
                json!({"name": "Ada", "email": "Ada@Example.org", "age": 36, "status": "active"}),
            ),
            entity(
                "c1",
                "Company",
                json!({"name": "Acme", "ticker": "ACME", "revenue": 12.5}),
            ),
        ],
        vec![relation("r1", "WORKS_FOR", "p1", "c1")],
    )
}

fn codes_for(schema: &OntologySchema, es: &[Entity], rs: &[Relation], id: &str) -> Vec<String> {
    let mut v: Vec<String> = validate_graph(schema, SchemaMode::Strict, es, rs)
        .into_iter()
        .filter(|v| v.item_id == id)
        .map(|v| v.code)
        .collect();
    v.sort();
    v
}

#[test]
fn shapes_read_into_types_properties_and_constraints() {
    let (s, _) = read(SHAPES);
    let types: Vec<&str> = s.entity_types.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(types, ["Person", "Company"]);

    let person = &s.entity_types[0];
    assert_eq!(
        person.description.as_deref(),
        Some("Someone on the payroll")
    );
    assert_eq!(person.iri.as_deref(), Some("http://example.org/hr#Person"));
    let props: Vec<(&str, &str, bool)> = person
        .properties
        .iter()
        .map(|(k, d)| (k.as_str(), d.prop_type.as_str(), d.required))
        .collect();
    assert_eq!(
        props,
        [
            ("age", "integer", false),
            ("email", "string", false),
            ("name", "string", true),
            ("phone", "string", false),
            ("status", "string", false),
        ]
    );
    assert_eq!(
        person.properties["name"].description.as_deref(),
        Some("Full legal name")
    );
    assert_eq!(
        person.properties["status"].enum_values,
        Some(vec![
            "active".into(),
            "on_leave".into(),
            "terminated".into()
        ])
    );

    let company = &s.entity_types[1];
    let props: Vec<(&str, &str, bool)> = company
        .properties
        .iter()
        .map(|(k, d)| (k.as_str(), d.prop_type.as_str(), d.required))
        .collect();
    assert_eq!(
        props,
        [
            ("name", "string", true),
            ("revenue", "number", false),
            ("ticker", "string", false),
        ]
    );

    assert_eq!(s.relation_types.len(), 1, "{:#?}", s.relation_types);
    let works = &s.relation_types[0];
    assert_eq!(
        (
            works.name.as_str(),
            works.source.as_str(),
            works.target.as_str()
        ),
        ("WORKS_FOR", "Person", "Company")
    );
    assert_eq!(works.cardinality.as_deref(), Some("many_to_one"));
    assert_eq!(works.description.as_deref(), Some("Current employer"));
    assert_eq!(works.iri.as_deref(), Some("http://example.org/hr#worksFor"));

    let mut want = vec![
        json!(["pattern", "Person.email", {"pattern": "^[^@\\s]+@[^@\\s]+\\.[a-z]+$", "flags": "i"}]),
        json!(["range", "Person.age", {"min": 0, "max": 150}]),
        json!(["pattern", "Company.ticker", {"pattern": "^[A-Z]+$"}]),
        json!(["range", "Company.ticker", {"min_length": 1, "max_length": 5}]),
        json!(["range", "Company.revenue", {"min": 0, "min_exclusive": true}]),
        json!(["relation_count", "Company", {"relation": "WORKS_FOR", "min": 1, "direction": "in"}]),
    ];
    want.sort_by_key(|v| v.to_string());
    assert_eq!(constraints(&s), want);
}

#[test]
fn unread_shacl_rules_are_warned_by_name_and_count_and_read_ones_are_not() {
    let (_, ws) = read(SHAPES);
    let shacl: Vec<&String> = ws.iter().filter(|w| w.contains("sh:")).collect();
    assert_eq!(shacl.len(), 2, "{ws:#?}");
    assert!(
        ws.iter()
            .any(|w| w.contains("sh:or not read (1)") && w.contains("PersonShape on phone")),
        "{ws:#?}"
    );
    assert!(
        ws.iter()
            .any(|w| w.contains("sh:sparql not read (1)") && w.contains("PersonShape")),
        "{ws:#?}"
    );
    for read in [
        "sh:NodeShape",
        "sh:targetClass",
        "sh:property",
        "sh:path",
        "sh:inversePath",
        "sh:datatype",
        "sh:class",
        "sh:minCount",
        "sh:maxCount",
        "sh:in ",
        "sh:pattern",
        "sh:flags",
        "sh:minInclusive",
        "sh:maxInclusive",
        "sh:minExclusive",
        "sh:minLength",
        "sh:maxLength",
        "sh:name",
        "sh:description",
        // Inside the sh:sparql rule: reported with it, not on its own.
        "sh:select",
        "sh:message",
        "sh:SPARQLConstraint",
    ] {
        assert!(
            !ws.iter().any(|w| w.contains(read)),
            "{read} reported as not read: {ws:#?}"
        );
    }
}

#[test]
fn facts_that_break_a_shape_are_caught_and_valid_ones_pass() {
    let (s, _) = read(SHAPES);
    let (es, rs) = valid_people();
    assert!(
        validate_graph(&s, SchemaMode::Strict, &es, &rs).is_empty(),
        "{:#?}",
        validate_graph(&s, SchemaMode::Strict, &es, &rs)
    );

    let bad = |props: Value| {
        let (mut es, rs) = valid_people();
        es[0] = entity("p1", "Person", props);
        codes_for(&s, &es, &rs, "p1")
    };
    let ok = json!({"name": "Ada", "email": "ada@example.org", "age": 36, "status": "active"});
    let with = |k: &str, v: Value| {
        let mut p = ok.clone();
        p[k] = v;
        p
    };
    assert_eq!(bad(with("age", json!(200))), ["CONSTRAINT_RANGE"]);
    assert_eq!(bad(with("age", json!(-1))), ["CONSTRAINT_RANGE"]);
    assert_eq!(bad(with("age", json!(150))), Vec::<String>::new());
    assert_eq!(
        bad(with("email", json!("ada at example"))),
        ["CONSTRAINT_PATTERN"]
    );
    // `sh:flags "i"`: upper case still matches.
    assert_eq!(
        bad(with("email", json!("ADA@EXAMPLE.ORG"))),
        Vec::<String>::new()
    );
    assert_eq!(bad(with("status", json!("fired"))), ["ENUM_VIOLATION"]);
    let mut nameless = ok.clone();
    nameless.as_object_mut().unwrap().remove("name");
    assert_eq!(bad(nameless), ["MISSING_REQUIRED_PROPERTY"]);

    // A company with no employee breaks `sh:minCount 1` on the inverse path.
    let (es, _) = valid_people();
    assert_eq!(codes_for(&s, &es, &[], "c1"), ["CONSTRAINT_RELATION_COUNT"]);
    // A second employer breaks `sh:maxCount 1`.
    let (mut es, mut rs) = valid_people();
    es.push(entity("c2", "Company", json!({"name": "Beta"})));
    rs.push(relation("r2", "WORKS_FOR", "p1", "c2"));
    let v = validate_graph(&s, SchemaMode::Strict, &es, &rs);
    assert!(
        v.iter().any(|x| x.code == "CARDINALITY_VIOLATION"),
        "{v:#?}"
    );
}

#[test]
fn exclusive_bounds_and_lengths_hold() {
    let (s, _) = read(SHAPES);
    let company = |props: Value| {
        let (mut es, rs) = valid_people();
        es[1] = entity("c1", "Company", props);
        codes_for(&s, &es, &rs, "c1")
    };
    // `sh:minExclusive 0`: zero itself is out, anything above it is in.
    assert_eq!(
        company(json!({"name": "Acme", "revenue": 0})),
        ["CONSTRAINT_RANGE"]
    );
    assert_eq!(
        company(json!({"name": "Acme", "revenue": 0.01})),
        Vec::<String>::new()
    );
    assert_eq!(
        company(json!({"name": "Acme", "revenue": -3})),
        ["CONSTRAINT_RANGE"]
    );
    // `sh:minLength 1` / `sh:maxLength 5`.
    assert_eq!(
        company(json!({"name": "Acme", "ticker": "TOOLONG"})),
        ["CONSTRAINT_RANGE"]
    );
    assert_eq!(
        company(json!({"name": "Acme", "ticker": "ABCDE"})),
        Vec::<String>::new()
    );
    assert_eq!(
        company(json!({"name": "Acme", "ticker": ""})),
        ["CONSTRAINT_PATTERN", "CONSTRAINT_RANGE"]
    );
}

fn ir_with(schema: OntologySchema) -> OntologyIR {
    let meta = serde_json::from_value(json!({
        "input_modality": "text", "schema_mode": "strict", "extraction_strategy": "test",
        "cache_hit": false, "provider": "test", "model_used": "test", "elapsed_ms": 0
    }))
    .unwrap();
    let (entities, relations) = valid_people();
    OntologyIR {
        meta,
        schema,
        entities,
        relations,
        proposed_extensions: Default::default(),
        source: Default::default(),
        passages: Vec::new(),
        glossary: Vec::new(),
        held: Vec::new(),
    }
}

#[test]
fn turtle_and_json_ld_output_carry_the_shapes_and_read_back_to_the_same_rules() {
    let (s, _) = read(SHAPES);
    let want = property_shapes(&s);
    assert_eq!(want.len(), 9, "{want:#?}");
    let ir = ir_with(s);

    let ttl = ontology_engine::serializer::turtle::serialize(&ir, "urn:ontology-anything:");
    assert!(ttl.contains("oa:PersonShape a sh:NodeShape"), "{ttl}");
    assert!(ttl.contains("sh:minExclusive \"0\"^^xsd:integer"), "{ttl}");
    let (back, ws, _) = schema_from_text(&ttl, "ttl").unwrap();
    back.validate().unwrap();
    assert!(
        !ws.iter().any(|w| w.contains("sh:")),
        "the output's own shapes must read back whole: {ws:#?}"
    );
    assert_eq!(property_shapes(&back), want);

    let doc = ontology_engine::serializer::json_ld::serialize(&ir);
    let (back, ws, _) = schema_from_text(&doc.to_string(), "jsonld").unwrap();
    back.validate().unwrap();
    assert!(!ws.iter().any(|w| w.contains("sh:")), "{ws:#?}");
    assert_eq!(property_shapes(&back), want);
}

#[test]
fn the_same_shapes_in_json_ld_give_the_same_schema() {
    let (ttl, ttl_w) = read(SHAPES);
    let (jsonld, jsonld_w) = read(SHAPES_JSONLD);
    assert_eq!(
        serde_json::to_value(&jsonld).unwrap(),
        serde_json::to_value(&ttl).unwrap()
    );
    assert_eq!(constraints(&jsonld), constraints(&ttl));
    assert_eq!(jsonld_w, ttl_w);
}

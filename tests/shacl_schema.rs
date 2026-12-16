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

/// A schema built from JSON, checked.
fn schema_of(v: Value) -> OntologySchema {
    let s: OntologySchema = serde_json::from_value(v).unwrap();
    s.validate().unwrap_or_else(|e| panic!("{e}"));
    s
}

/// The constraints of `kind`, sorted.
fn constraints_of(s: &OntologySchema, kind: &str) -> Vec<Value> {
    constraints(s)
        .into_iter()
        .filter(|c| c[0] == kind)
        .collect()
}

/// The Turtle and JSON-LD outputs of `schema`, read back: `(format, schema, warnings)`.
fn written_and_read_back(
    schema: OntologySchema,
) -> Vec<(&'static str, OntologySchema, Vec<String>)> {
    let ir = ir_with(schema);
    let ttl = ontology_engine::serializer::turtle::serialize(&ir, "urn:ontology-anything:");
    let doc = ontology_engine::serializer::json_ld::serialize(&ir).to_string();
    [("turtle", ttl, "ttl"), ("json-ld", doc, "jsonld")]
        .into_iter()
        .map(|(name, text, ext)| {
            let (back, ws, _) = schema_from_text(&text, ext).unwrap_or_else(|e| panic!("{e}"));
            back.validate().unwrap_or_else(|e| panic!("{name}: {e}"));
            (name, back, ws)
        })
        .collect()
}

/// Person, Manager and Team with HR relations: every `relation_count` below is valid.
fn org_schema(constraints: Value) -> OntologySchema {
    schema_of(json!({
        "entity_types": [
            {"name": "Person", "properties": {"name": {"type": "string", "required": true}}},
            {"name": "Manager", "subclass_of": "Person"},
            {"name": "Team", "properties": {"title": {"type": "string"}}}
        ],
        "relation_types": [
            {"name": "REPORTS_TO", "source": "Person", "target": "Person"},
            {"name": "MEMBER_OF", "source": "Person", "target": "Team"}
        ],
        "constraints": constraints
    }))
}

#[test]
fn qualified_relation_count_round_trips() {
    let schema = org_schema(json!([
        {"kind": "relation_count", "target": "Person",
         "params": {"relation": "REPORTS_TO", "class": "Manager", "min": 1, "max": 1}},
        {"kind": "relation_count", "target": "Manager",
         "params": {"relation": "REPORTS_TO", "class": "Person", "min": 2, "direction": "in"}},
        {"kind": "relation_count", "target": "Team",
         "params": {"relation": "MEMBER_OF", "max": 9, "direction": "in"}}
    ]));
    let want = constraints_of(&schema, "relation_count");
    let shapes = property_shapes(&schema);
    assert_eq!(
        shapes
            .iter()
            .filter(|s| s.qualified_class.is_some())
            .count(),
        2,
        "{shapes:#?}"
    );

    let ir = ir_with(schema.clone());
    let ttl = ontology_engine::serializer::turtle::serialize(&ir, "urn:ontology-anything:");
    for line in [
        "[ sh:path oa:reports_to ; sh:qualifiedValueShape [ sh:class oa:Manager ] ; sh:qualifiedMinCount 1 ; sh:qualifiedMaxCount 1 ]",
        "[ sh:path [ sh:inversePath oa:reports_to ] ; sh:qualifiedValueShape [ sh:class oa:Person ] ; sh:qualifiedMinCount 2 ]",
        "[ sh:path [ sh:inversePath oa:member_of ] ; sh:class oa:Person ; sh:maxCount 9 ]",
    ] {
        assert!(ttl.contains(line), "missing {line}\n{ttl}");
    }
    for (name, back, ws) in written_and_read_back(schema) {
        assert!(ws.is_empty(), "{name}: {ws:#?}");
        assert_eq!(constraints_of(&back, "relation_count"), want, "{name}");
        assert_eq!(property_shapes(&back), shapes, "{name}");
    }
}

/// Qualified counts from a hand-written file: `[ sh:class C ]` and `[ sh:node S ]` with `S`
/// targeting a class read as class-qualified `relation_count`; a disjoint qualified shape
/// and one that is more than a class stay warnings that name Meta Ontology Lean.
#[test]
fn qualified_value_shapes_read_from_sh_class_and_sh_node_and_warn_otherwise() {
    let ttl = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/hr#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:Person a sh:NodeShape ; sh:targetClass ex:Person .
ex:Team a sh:NodeShape ; sh:targetClass ex:Team .
ex:ManagerShape a sh:NodeShape ; sh:targetClass ex:Manager .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:reportsTo ; sh:class ex:Person ] ,
    [ sh:path ex:reportsTo ; sh:qualifiedValueShape [ sh:class ex:Manager ] ;
      sh:qualifiedMinCount 1 ; sh:qualifiedValueShapesDisjoint false ] ,
    [ sh:path ex:memberOf ; sh:qualifiedValueShape [ sh:node ex:Team ] ; sh:qualifiedMaxCount 2 ] ,
    [ sh:path ex:memberOf ; sh:qualifiedValueShape [ sh:class ex:Team ] ;
      sh:qualifiedMinCount 1 ; sh:qualifiedValueShapesDisjoint true ] ,
    [ sh:path ex:reportsTo ; sh:qualifiedValueShape [ sh:class ex:Manager ; sh:minCount 1 ] ;
      sh:qualifiedMaxCount 3 ] .
"#;
    let (s, ws, _) = schema_from_text(ttl, "ttl").unwrap();
    s.validate().unwrap();
    assert_eq!(
        constraints_of(&s, "relation_count"),
        [
            json!(["relation_count", "Person", {"relation": "REPORTS_TO", "class": "Manager", "min": 1}]),
            json!(["relation_count", "Person", {"relation": "MEMBER_OF", "class": "Team", "max": 2}]),
        ]
    );
    let qualified: Vec<&String> = ws.iter().filter(|w| w.contains("sh:qualified")).collect();
    assert!(
        qualified
            .iter()
            .any(|w| w.contains("sh:qualifiedValueShape not read (2)")
                && w.contains("Meta Ontology Lean still checks it")),
        "{ws:#?}"
    );
}

#[test]
fn less_than_reads_from_sh_less_than_and_sh_less_than_or_equals() {
    let ttl = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/pm#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:ProjectShape a sh:NodeShape ; sh:targetClass ex:Project ;
  sh:property [ sh:path ex:startDate ; sh:datatype xsd:date ; sh:lessThan ex:endDate ] ,
    [ sh:path ex:endDate ; sh:datatype xsd:date ] ,
    [ sh:path ex:budgetSpent ; sh:datatype xsd:decimal ; sh:lessThanOrEquals ex:budget ] ,
    [ sh:path ex:budget ; sh:datatype xsd:decimal ] .
"#;
    let (s, ws, _) = schema_from_text(ttl, "ttl").unwrap();
    s.validate().unwrap();
    assert!(!ws.iter().any(|w| w.contains("sh:")), "{ws:#?}");
    assert_eq!(
        constraints_of(&s, "less_than"),
        [
            json!(["less_than", "Project.budget_spent", {"other": "budget", "or_equals": true}]),
            json!(["less_than", "Project.start_date", {"other": "end_date", "or_equals": false}]),
        ]
    );
}

fn project_schema(or_equals: bool) -> OntologySchema {
    schema_of(json!({
        "entity_types": [
            {"name": "Project", "properties": {
                "name": {"type": "string", "required": true},
                "start_date": {"type": "date"},
                "end_date": {"type": "date"}
            }}
        ],
        "relation_types": [],
        "constraints": [
            {"kind": "less_than", "target": "Project.start_date",
             "params": {"other": "end_date", "or_equals": or_equals}}
        ]
    }))
}

#[test]
fn less_than_round_trips_through_turtle_and_json_ld() {
    for or_equals in [false, true] {
        let schema = project_schema(or_equals);
        let want = constraints_of(&schema, "less_than");
        let ir = ir_with(schema.clone());
        let ttl = ontology_engine::serializer::turtle::serialize(&ir, "urn:ontology-anything:");
        let facet = if or_equals {
            "sh:lessThanOrEquals"
        } else {
            "sh:lessThan"
        };
        assert!(
            ttl.contains(&format!("[ sh:path oa:start_date ; {facet} oa:end_date ]")),
            "{ttl}"
        );
        for (name, back, ws) in written_and_read_back(schema.clone()) {
            assert!(!ws.iter().any(|w| w.contains("sh:")), "{name}: {ws:#?}");
            assert_eq!(constraints_of(&back, "less_than"), want, "{name}");
            assert_eq!(property_shapes(&back), property_shapes(&schema), "{name}");
        }
    }
}

#[test]
fn less_than_in_yaml_schema_names_a_misspelled_param() {
    let yaml = r#"
entity_types:
  - name: Project
    properties:
      start_date: { type: date }
      end_date: { type: date }
relation_types: []
constraints:
  - { kind: less_than, target: Project.start_date, params: { othr: end_date } }
"#;
    let err = match schema_from_text(yaml, "yaml") {
        Ok((s, _, _)) => s.validate().unwrap_err().to_string(),
        Err(e) => e.to_string(),
    };
    assert!(
        err.contains("unknown key 'othr' (did you mean 'other'?)"),
        "{err}"
    );

    let ok = yaml.replace("othr", "other");
    let (s, _, _) = schema_from_text(&ok, "yaml").unwrap();
    s.validate().unwrap();
    assert_eq!(
        constraints_of(&s, "less_than"),
        [json!(["less_than", "Project.start_date", {"other": "end_date"}])]
    );
}

#[test]
fn less_than_holds_strictly_and_or_equals_lets_equal_values_pass() {
    let project = |start: Value, end: Value| {
        vec![entity(
            "p1",
            "Project",
            json!({"name": "Apollo", "start_date": start, "end_date": end}),
        )]
    };
    let strict = project_schema(false);
    let loose = project_schema(true);
    let codes = |s: &OntologySchema, es: &[Entity]| codes_for(s, es, &[], "p1");
    let ok = Vec::<String>::new();
    let broken = vec!["CONSTRAINT_LESS_THAN".to_string()];

    let before = project(json!("2024-01-01"), json!("2024-06-30"));
    assert_eq!(codes(&strict, &before), ok);
    let late = project(json!("2024-07-01"), json!("2024-06-30"));
    assert_eq!(codes(&strict, &late), broken);
    assert_eq!(codes(&loose, &late), broken);
    // The same day: `sh:lessThan` breaks, `sh:lessThanOrEquals` holds.
    let same = project(json!("2024-06-30"), json!("2024-06-30"));
    assert_eq!(codes(&strict, &same), broken);
    assert_eq!(codes(&loose, &same), ok);
    // A date and a date-time cannot be compared, which breaks the rule as in MOL.
    let mixed = project(json!("2024-01-01"), json!("2024-06-30T09:00:00"));
    assert_eq!(codes(&loose, &mixed), broken);
    // A missing end leaves nothing to compare.
    let open = vec![entity(
        "p1",
        "Project",
        json!({"name": "Apollo", "start_date": "2024-01-01"}),
    )];
    assert_eq!(codes(&strict, &open), ok);
}

/// `extract projects.csv --offline -m strict`: a project whose start is after its end is
/// held as `schema_violation`, the way a `range` break is, and the others stay.
#[test]
fn less_than_holds_a_project_that_starts_after_it_ends_in_strict_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let csv = dir.path().join("projects.csv");
    std::fs::write(
        &csv,
        "name,start_date,end_date\nApollo,2024-01-01,2024-06-30\nGemini,2024-09-01,2024-03-31\nMercury,2024-05-05,2024-05-05\n",
    )
    .unwrap();
    let schema = dir.path().join("schema.yaml");
    std::fs::write(
        &schema,
        r#"
entity_types:
  - name: Project
    keys: [name]
    properties:
      name: { type: string, required: true }
      start_date: { type: date }
      end_date: { type: date }
relation_types: []
constraints:
  - { kind: less_than, target: Project.start_date, params: { other: end_date } }
"#,
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .arg("extract")
        .arg(&csv)
        .args(["--offline", "-m", "strict", "--schema"])
        .arg(&schema)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let kept: Vec<&str> = v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["type"] == "Project")
        .filter_map(|x| x["properties"]["name"].as_str())
        .collect();
    assert_eq!(kept, ["Apollo"], "{v:#}");
    let held = v["held"].as_array().unwrap();
    let reason = |name: &str| {
        held.iter()
            .find(|h| h["name"] == name)
            .map(|h| (h["reason"].clone(), h["detail"]["code"].clone()))
    };
    let broken = Some((json!("schema_violation"), json!("CONSTRAINT_LESS_THAN")));
    assert_eq!(reason("Gemini"), broken, "{v:#}");
    // The same day breaks `sh:lessThan` (strictly less).
    assert_eq!(reason("Mercury"), broken, "{v:#}");
}

/// auto_ontology_mcp keeps a `less_than` rule in `define_entity.ontology.constraints` as
/// given (the store takes any rule there), so it raises no store loss warning.
#[test]
fn less_than_travels_in_auto_ontology_mcp_ontology_constraints() {
    let ir = ir_with(project_schema(false));
    let out = ontology_engine::serializer::auto_ontology_mcp::serialize(&ir);
    let text = out.to_string();
    assert!(
        text.contains(r#""kind":"less_than""#),
        "less_than is not in the output: {text}"
    );
    let warnings = out["meta"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !warnings
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.contains("less_than"))),
        "{warnings:#?}"
    );
}

/// Turtle moves a pattern's leading inline flags to `sh:flags` and puts one comment line
/// above the shape for syntax Meta Ontology Lean's XPath regex does not read; the
/// pattern reads back to the same rule.
#[test]
fn xpath_patterns_move_inline_flags_and_warn_about_unread_syntax() {
    let schema = schema_of(json!({
        "entity_types": [
            {"name": "Person", "properties": {
                "name": {"type": "string"},
                "email": {"type": "string"},
                "code": {"type": "string"}
            }}
        ],
        "relation_types": [],
        "constraints": [
            {"kind": "pattern", "target": "Person.email", "params": {"pattern": "(?is)^[a-z.]+@x\\.org$"}},
            {"kind": "pattern", "target": "Person.name", "params": {"pattern": "^\\p{Lu}\\w+\\b"}},
            {"kind": "pattern", "target": "Person.code", "params": {"pattern": "^[A-Z]{3}-\\d+$", "flags": "m"}}
        ]
    }));
    let ir = ir_with(schema.clone());
    let ttl = ontology_engine::serializer::turtle::serialize(&ir, "urn:ontology-anything:");
    assert!(
        ttl.contains(r#"[ sh:path oa:email ; sh:pattern "^[a-z.]+@x\\.org$" ; sh:flags "is" ]"#),
        "{ttl}"
    );
    let comments: Vec<&str> = ttl
        .lines()
        .filter(|l| l.starts_with("# sh:pattern"))
        .collect();
    assert_eq!(
        comments,
        ["# sh:pattern on Person.name uses \\p{..}, \\b, which XPath regex (Meta Ontology Lean) does not read"],
        "{ttl}"
    );
    let at = ttl.find(comments[0]).unwrap();
    assert!(ttl[at..]
        .lines()
        .nth(1)
        .unwrap()
        .starts_with("oa:PersonShape a sh:NodeShape"));
    for (name, back, ws) in written_and_read_back(schema.clone()) {
        assert!(!ws.iter().any(|w| w.contains("sh:")), "{name}: {ws:#?}");
        assert_eq!(property_shapes(&back), property_shapes(&schema), "{name}");
        assert!(
            constraints_of(&back, "pattern").contains(&json!([
                "pattern", "Person.email", {"pattern": "^[a-z.]+@x\\.org$", "flags": "is"}
            ])),
            "{name}"
        );
    }
}
